/**
 * Entity reference grammar (ADR-0008): a port of `crates/platform/core/src/refs.rs`.
 *
 * ```text
 * ref      := key [ "/" child ] [ anchor ] | external
 * key      := PREFIX "-" NUMBER        PREFIX = [A-Z]{1,4}, NUMBER = [1-9][0-9]{0,11}
 * child    := KIND "-" NUMBER          KIND = [a-z][a-z0-9]*
 * anchor   := "@" TIME | "#" FRAGMENT  FRAGMENT = [A-Za-z0-9_-]{1,64}
 * external := NAMESPACE ":" ID         NAMESPACE = [a-z][a-z0-9_]*, ID = [A-Za-z0-9_.:-]{1,200}
 * text     := "[[" ref [ "|" label ] "]]"
 * ```
 *
 * The parse order and the error kinds follow the Rust code, so a given input fails with the same kind on both
 * sides. Differences that matter when porting from Rust to JavaScript:
 * - Case mapping is ASCII-only (`to_ascii_uppercase`), never `toUpperCase()`.
 * - Labels are trimmed over Rust's `char::is_whitespace` (Unicode White_Space) and counted in code points.
 * - Indexes are UTF-16 units. Everything before a `trailing` offset is ASCII, so they equal Rust's byte offsets.
 */

/** Largest number accepted in a key (`[1-9][0-9]{0,11}`). */
const MAX_NUMBER = 999_999_999_999;
/** Longest child kind accepted. */
const MAX_KIND_LEN = 32;
const MAX_FRAGMENT_LEN = 64;
const MAX_EXTERNAL_ID_LEN = 200;
const MAX_LABEL_CHARS = 200;
const MAX_U32 = 4_294_967_295;

export type RefParseErrorKind =
  | 'empty'
  | 'syntax'
  | 'prefix'
  | 'number'
  | 'child'
  | 'time'
  | 'fragment'
  | 'namespace'
  | 'external_id'
  | 'trailing'
  | 'text';

export type Anchor = { type: 'time'; seconds: number } | { type: 'fragment'; fragment: string };

export interface KeyRef {
  type: 'key';
  prefix: string;
  number: number;
  child?: { kind: string; number: number };
  anchor?: Anchor;
}

export interface ExternalRef {
  type: 'external';
  namespace: string;
  id: string;
}

export type Ref = KeyRef | ExternalRef;

export type ParseResult<T> =
  { ok: true; value: T } | { ok: false; error: RefParseErrorKind; offset?: number };

export interface TextRef {
  ref: Ref;
  label?: string;
}

/** Internal: mirrors Rust's `Result<_, RefParseError>` with `?`. Never escapes the public functions. */
class RefError extends Error {
  readonly kind: RefParseErrorKind;
  readonly offset: number | undefined;
  constructor(kind: RefParseErrorKind, offset?: number) {
    super(kind);
    this.kind = kind;
    this.offset = offset;
  }
}

function fail(kind: RefParseErrorKind, offset?: number): never {
  throw new RefError(kind, offset);
}

function guard<T>(run: () => T): ParseResult<T> {
  try {
    return { ok: true, value: run() };
  } catch (e) {
    if (e instanceof RefError) {
      return e.offset === undefined
        ? { ok: false, error: e.kind }
        : { ok: false, error: e.kind, offset: e.offset };
    }
    throw e;
  }
}

// --- ASCII helpers (byte predicates in Rust; every non-ASCII UTF-16 unit is > 0x7f and fails them) ---

const isDigit = (c: number) => c >= 0x30 && c <= 0x39;
const isUpper = (c: number) => c >= 0x41 && c <= 0x5a;
const isLower = (c: number) => c >= 0x61 && c <= 0x7a;
const isAlnum = (c: number) => isDigit(c) || isUpper(c) || isLower(c);

const asciiUpper = (s: string) => s.replace(/[a-z]/g, (c) => c.toUpperCase());
const asciiLower = (s: string) => s.replace(/[A-Z]/g, (c) => c.toLowerCase());

/** Index of the first unit failing `ok`, or the string length (Rust: `position(..).unwrap_or(len)`). */
function positionNot(s: string, from: number, ok: (c: number) => boolean): number {
  let i = from;
  while (i < s.length && ok(s.charCodeAt(i))) i++;
  return i;
}

const allUnits = (s: string, ok: (c: number) => boolean) => positionNot(s, 0, ok) === s.length;

// --- numbers ---

function checkNumber(n: number): number {
  if (n >= 1 && n <= MAX_NUMBER) return n;
  return fail('number');
}

/** Parses `[1-9][0-9]{0,11}`. */
function parseNumber(digits: string): number {
  if (digits.length === 0 || digits.length > 12 || digits.startsWith('0')) return fail('number');
  // At most 12 ASCII digits (the caller took them with isDigit): exact in a double.
  return checkNumber(Number(digits));
}

/** Parses ASCII digits of any length as a number, or `null` when it is empty, not digits, or above `limit`. */
function parseDigitsAtMost(s: string, limit: number): number | null {
  if (s.length === 0 || !allUnits(s, isDigit)) return null;
  const trimmed = s.replace(/^0+/, '');
  if (trimmed.length > 16) return null; // far above any limit used here, and beyond exact doubles
  const n = trimmed.length === 0 ? 0 : Number(trimmed);
  return n <= limit ? n : null;
}

// --- anchors ---

function parseTime(t: string): number {
  const last = t.charCodeAt(t.length - 1);
  let total: number;
  if (t.length > 0 && (last === 0x73 || last === 0x53)) {
    // `<seconds>s`
    const secs = parseDigitsAtMost(t.slice(0, -1), MAX_U32);
    if (secs === null) return fail('time');
    total = secs;
  } else {
    const parts = t.split(':');
    // minutes and seconds are fixed-width below 60; the hour field is unbounded
    const two = (s: string): number | null => {
      if (s.length !== 2) return null;
      const v = parseDigitsAtMost(s, 99);
      return v !== null && v < 60 ? v : null;
    };
    const [a, b, c] = parts;
    if (
      parts.length === 2 &&
      a !== undefined &&
      b !== undefined &&
      a.length >= 1 &&
      a.length <= 2
    ) {
      const m = parseDigitsAtMost(a, 99);
      const s = two(b);
      if (m === null || s === null) return fail('time');
      total = m * 60 + s;
    } else if (parts.length === 3 && a !== undefined && b !== undefined && c !== undefined) {
      // Hours above u32 would overflow the total anyway, so a bound of u32 is exact.
      const h = parseDigitsAtMost(a, MAX_U32);
      const m = two(b);
      const s = two(c);
      if (h === null || m === null || s === null) return fail('time');
      total = h * 3600 + m * 60 + s;
    } else {
      return fail('time');
    }
  }
  if (total > MAX_U32) return fail('time');
  return total;
}

function newFragment(s: string): string {
  const ok =
    s.length > 0 &&
    s.length <= MAX_FRAGMENT_LEN &&
    allUnits(s, (c) => isAlnum(c) || c === 0x5f || c === 0x2d);
  return ok ? s : fail('fragment');
}

/** Parses `@TIME` or `#FRAGMENT` (the leading marker included). */
function parseAnchor(s: string): Anchor {
  switch (s.charCodeAt(0)) {
    case 0x40:
      return { type: 'time', seconds: parseTime(s.slice(1)) };
    case 0x23:
      return { type: 'fragment', fragment: newFragment(s.slice(1)) };
    default:
      return fail('syntax');
  }
}

function formatAnchor(a: Anchor): string {
  if (a.type === 'fragment') return `#${a.fragment}`;
  const pad = (n: number) => String(n).padStart(2, '0');
  const secs = a.seconds;
  if (secs < 3600) return `@${pad(Math.floor(secs / 60))}:${pad(secs % 60)}`;
  return `@${pad(Math.floor(secs / 3600))}:${pad(Math.floor(secs / 60) % 60)}:${pad(secs % 60)}`;
}

// --- refs ---

function newChild(kindRaw: string, n: number): { kind: string; number: number } {
  const kind = asciiLower(kindRaw);
  const ok =
    kind.length <= MAX_KIND_LEN &&
    kind.length > 0 &&
    isLower(kind.charCodeAt(0)) &&
    allUnits(kind, (c) => isLower(c) || isDigit(c));
  if (!ok) return fail('child');
  if (!(n >= 1 && n <= MAX_NUMBER)) return fail('child');
  return { kind, number: n };
}

function newExternal(namespaceRaw: string, id: string): ExternalRef {
  const namespace = asciiLower(namespaceRaw);
  const nsOk =
    namespace.length > 0 &&
    isLower(namespace.charCodeAt(0)) &&
    allUnits(namespace, (c) => isLower(c) || isDigit(c) || c === 0x5f);
  if (!nsOk) return fail('namespace');
  const idOk =
    id.length > 0 &&
    id.length <= MAX_EXTERNAL_ID_LEN &&
    allUnits(id, (c) => isAlnum(c) || c === 0x5f || c === 0x2e || c === 0x3a || c === 0x2d);
  if (!idOk) return fail('external_id');
  return { type: 'external', namespace, id };
}

function parseKey(s: string, dash: number): KeyRef {
  const prefix = asciiUpper(s.slice(0, dash));
  if (!(prefix.length >= 1 && prefix.length <= 4 && allUnits(prefix, isUpper)))
    return fail('prefix');
  const afterDash = dash + 1;
  const digitsEnd = positionNot(s, afterDash, isDigit);
  const number = parseNumber(s.slice(afterDash, digitsEnd));
  let pos = digitsEnd;

  const result: KeyRef = { type: 'key', prefix, number };
  if (s.charCodeAt(pos) === 0x2f && pos < s.length) {
    const kindStart = pos + 1;
    const kindEnd = positionNot(s, kindStart, isAlnum);
    if (s.charCodeAt(kindEnd) !== 0x2d || kindEnd >= s.length) return fail('child');
    const numStart = kindEnd + 1;
    const numEnd = positionNot(s, numStart, isDigit);
    let num: number;
    try {
      num = parseNumber(s.slice(numStart, numEnd));
    } catch (e) {
      if (e instanceof RefError) return fail('child');
      throw e;
    }
    result.child = newChild(s.slice(kindStart, kindEnd), num);
    pos = numEnd;
  }

  const rest = s.slice(pos);
  if (rest.length === 0) return result;
  const lead = rest.charCodeAt(0);
  if (lead === 0x40 || lead === 0x23) {
    result.anchor = parseAnchor(rest);
    return result;
  }
  return fail('trailing', pos);
}

function parseRefInner(s: string): Ref {
  if (s.length === 0) return fail('empty');
  const lead = positionNot(s, 0, (c) => isAlnum(c) || c === 0x5f);
  const c = lead < s.length ? s.charCodeAt(lead) : -1;
  if (c === 0x2d) return parseKey(s, lead);
  if (c === 0x3a) return newExternal(s.slice(0, lead), s.slice(lead + 1));
  return fail('syntax');
}

/** Parses a reference. Never throws. */
export function parseRef(input: string): ParseResult<Ref> {
  return guard(() => parseRefInner(input));
}

/** The canonical form, e.g. `M-41@01:40`. */
export function formatRef(ref: Ref): string {
  if (ref.type === 'external') return `${ref.namespace}:${ref.id}`;
  let out = `${ref.prefix}-${String(ref.number)}`;
  if (ref.child) out += `/${ref.child.kind}-${String(ref.child.number)}`;
  if (ref.anchor) out += formatAnchor(ref.anchor);
  return out;
}

/** The canonical form without the anchor: anchors are not identity. */
export function refIdentity(ref: Ref): string {
  if (ref.type === 'external') return formatRef(ref);
  const withoutAnchor: KeyRef = { ...ref };
  delete withoutAnchor.anchor;
  return formatRef(withoutAnchor);
}

// --- text refs ---

/** Rust's `char::is_whitespace`: Unicode White_Space (includes U+0085, excludes U+FEFF). */
function isRustWhitespace(cp: number): boolean {
  return (
    (cp >= 0x09 && cp <= 0x0d) ||
    cp === 0x20 ||
    cp === 0x85 ||
    cp === 0xa0 ||
    cp === 0x1680 ||
    (cp >= 0x2000 && cp <= 0x200a) ||
    cp === 0x2028 ||
    cp === 0x2029 ||
    cp === 0x202f ||
    cp === 0x205f ||
    cp === 0x3000
  );
}

/** Rust's `str::trim`. All whitespace is in the BMP, so UTF-16 units are enough. */
function rustTrim(s: string): string {
  let start = 0;
  let end = s.length;
  while (start < end && isRustWhitespace(s.charCodeAt(start))) start++;
  while (end > start && isRustWhitespace(s.charCodeAt(end - 1))) end--;
  return s.slice(start, end);
}

function codePointCount(s: string): number {
  return Array.from(s).length;
}

function checkLabel(raw: string): string {
  const label = rustTrim(raw);
  if (label.length === 0) return fail('text');
  if (codePointCount(label) > MAX_LABEL_CHARS) return fail('text');
  if (label.includes(']]')) return fail('text');
  if (label.includes('\n') || label.includes('\r')) return fail('text');
  return label;
}

/** Parses `[[ref]]` or `[[ref|label]]`. Never throws. */
export function parseTextRef(input: string): ParseResult<TextRef> {
  return guard(() => {
    if (!input.startsWith('[[')) return fail('text');
    const afterOpen = input.slice(2);
    if (!afterOpen.endsWith(']]')) return fail('text');
    const inner = afterOpen.slice(0, -2);
    const bar = inner.indexOf('|');
    if (bar === -1) return { ref: parseRefInner(inner) };
    const ref = parseRefInner(inner.slice(0, bar));
    return { ref, label: checkLabel(inner.slice(bar + 1)) };
  });
}

/** `[[ref]]` or `[[ref|label]]`. */
export function formatTextRef(t: TextRef): string {
  return t.label === undefined ? `[[${formatRef(t.ref)}]]` : `[[${formatRef(t.ref)}|${t.label}]]`;
}
