/**
 * Test-only helpers for `vectors.test.ts`. Not exported from the package.
 *
 * The Rust export (`crates/platform/core/testdata/refs-grammar.json`, ADR-0008) is the authority. `vectors.json`
 * is a TypeScript-only supplement. Everything here is a pure function over parsed JSON so the checker can be
 * tested against in-memory copies.
 */
import { formatRef, formatTextRef, parseRef, parseTextRef } from './grammar.ts';
import type { Ref, RefParseErrorKind } from './grammar.ts';

/** Error names as the Rust export writes them (the `Debug` form of `RefParseError`). */
export type RustErrorName =
  | 'Empty'
  | 'Syntax'
  | 'Prefix'
  | 'Number'
  | 'Child'
  | 'Time'
  | 'Fragment'
  | 'Namespace'
  | 'ExternalId'
  | 'Trailing'
  | 'Text';

export const ERROR_MAP: Record<RustErrorName, RefParseErrorKind> = {
  Empty: 'empty',
  Syntax: 'syntax',
  Prefix: 'prefix',
  Number: 'number',
  Child: 'child',
  Time: 'time',
  Fragment: 'fragment',
  Namespace: 'namespace',
  ExternalId: 'external_id',
  Trailing: 'trailing',
  Text: 'text',
};

export function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

export function mapErrorName(name: unknown): RefParseErrorKind | null {
  if (typeof name !== 'string') return null;
  return Object.hasOwn(ERROR_MAP, name) ? ERROR_MAP[name as RustErrorName] : null;
}

export interface ExportCase {
  input: string;
  ok: boolean;
  canonical?: string;
  parts?: Record<string, unknown>;
  ref?: string;
  label?: string;
  error?: string;
}

export interface GrammarExport {
  regex: { ref: string; key_ref: string; external_ref: string; text_ref: string };
  parse: ExportCase[];
  text: ExportCase[];
  extract: unknown[];
}

function caseProblem(c: unknown, kind: 'parse' | 'text'): string | null {
  if (!isRecord(c)) return 'case is not an object';
  if (typeof c['input'] !== 'string') return 'case without input';
  const at = JSON.stringify(c['input']);
  if (typeof c['ok'] !== 'boolean') return `case without ok (${at})`;
  if (c['ok']) {
    if (kind === 'parse') {
      if (typeof c['canonical'] !== 'string') return `valid case without canonical (${at})`;
      if (!isRecord(c['parts'])) return `valid case without parts (${at})`;
    } else {
      if (typeof c['ref'] !== 'string') return `valid case without ref (${at})`;
      if (c['label'] !== undefined && typeof c['label'] !== 'string')
        return `label must be a string (${at})`;
    }
  } else if (mapErrorName(c['error']) === null) {
    return `unknown Rust error name ${JSON.stringify(c['error'])} (${at})`;
  }
  return null;
}

/** Returns a description of the first shape problem in the Rust export, or null. */
export function exportShapeProblem(file: unknown): string | null {
  if (!isRecord(file)) return 'export is not an object';
  if (file['version'] !== 1) return 'version must be 1';
  const regex = file['regex'];
  if (!isRecord(regex)) return 'regex must be an object';
  for (const key of ['ref', 'key_ref', 'external_ref', 'text_ref']) {
    if (typeof regex[key] !== 'string' || regex[key].length === 0) return `regex.${key} missing`;
  }
  for (const key of ['parse', 'text', 'extract'] as const) {
    const list = file[key];
    if (!Array.isArray(list) || list.length === 0) return `${key} must be a non-empty array`;
    for (const c of list as unknown[]) {
      if (key === 'extract') {
        if (
          !isRecord(c) ||
          typeof c['text'] !== 'string' ||
          !Array.isArray(c['autodetect']) ||
          !Array.isArray(c['found'])
        )
          return 'extract: case needs text, autodetect and found';
        continue;
      }
      const problem = caseProblem(c, key);
      if (problem) return `${key}: ${problem}`;
    }
  }
  return null;
}

/** Maps the export's `parts` to the TypeScript `Ref`. */
export function partsToRef(parts: Record<string, unknown>): Ref {
  const external = parts['external'];
  if (isRecord(external)) {
    return {
      type: 'external',
      namespace: external['namespace'] as string,
      id: external['id'] as string,
    };
  }
  const ref: Ref = {
    type: 'key',
    prefix: parts['prefix'] as string,
    number: parts['number'] as number,
  };
  const child = parts['child'];
  if (isRecord(child))
    ref.child = { kind: child['kind'] as string, number: child['number'] as number };
  const anchor = parts['anchor'];
  if (isRecord(anchor)) {
    if (typeof anchor['time'] === 'number') ref.anchor = { type: 'time', seconds: anchor['time'] };
    else if (typeof anchor['fragment'] === 'string')
      ref.anchor = { type: 'fragment', fragment: anchor['fragment'] };
  }
  return ref;
}

/** Compares the TypeScript parser with every `parse` and `text` case of the export. Returns the mismatches. */
export function compareExport(file: GrammarExport): string[] {
  const out: string[] = [];
  for (const c of file.parse) {
    const at = JSON.stringify(c.input);
    const r = parseRef(c.input);
    if (!c.ok) {
      if (r.ok) out.push(`parse ${at}: should fail with ${String(c.error)}`);
      else if (r.error !== mapErrorName(c.error))
        out.push(`parse ${at}: error ${r.error}, want ${String(c.error)}`);
      continue;
    }
    if (!r.ok) {
      out.push(`parse ${at}: should parse, got ${r.error}`);
      continue;
    }
    if (formatRef(r.value) !== c.canonical)
      out.push(`parse ${at}: canonical ${formatRef(r.value)}, want ${String(c.canonical)}`);
    const want = partsToRef(c.parts ?? {});
    if (JSON.stringify(r.value) !== JSON.stringify(want))
      out.push(`parse ${at}: value differs from parts`);
    const back = parseRef(c.canonical ?? '');
    if (!back.ok || JSON.stringify(back.value) !== JSON.stringify(r.value))
      out.push(`parse ${at}: canonical does not re-parse to the same value`);
  }
  for (const c of file.text) {
    const at = JSON.stringify(c.input);
    const t = parseTextRef(c.input);
    if (!c.ok) {
      if (t.ok) out.push(`text ${at}: should fail with ${String(c.error)}`);
      else if (t.error !== mapErrorName(c.error))
        out.push(`text ${at}: error ${t.error}, want ${String(c.error)}`);
      continue;
    }
    if (!t.ok) {
      out.push(`text ${at}: should parse, got ${t.error}`);
      continue;
    }
    if (formatRef(t.value.ref) !== c.ref)
      out.push(`text ${at}: ref ${formatRef(t.value.ref)}, want ${String(c.ref)}`);
    if (t.value.label !== c.label) out.push(`text ${at}: label differs`);
    const back = parseTextRef(formatTextRef(t.value));
    if (!back.ok || JSON.stringify(back.value) !== JSON.stringify(t.value))
      out.push(`text ${at}: formatted text ref does not re-parse to the same value`);
  }
  return out;
}

/**
 * The export's regexes are anchored (`^...$`). Every valid canonical form must match `ref` and `key_ref` or
 * `external_ref`; every formatted valid text ref must match `text_ref`. Compile failures are reported, not hidden.
 */
export function regexProblems(file: GrammarExport): string[] {
  const out: string[] = [];
  const compiled: Record<string, RegExp> = {};
  for (const [name, source] of Object.entries(file.regex)) {
    try {
      compiled[name] = new RegExp(source, 'u');
    } catch (e) {
      out.push(`regex.${name} does not compile in JavaScript: ${String(e)}`);
    }
  }
  const { ref, key_ref: keyRef, external_ref: externalRef, text_ref: textRef } = compiled;
  if (!ref || !keyRef || !externalRef || !textRef) return out;
  for (const c of file.parse) {
    if (!c.ok || c.canonical === undefined) continue;
    const external = isRecord(c.parts) && 'external' in c.parts;
    const specific = external ? externalRef : keyRef;
    if (!ref.test(c.canonical)) out.push(`ref does not match ${JSON.stringify(c.canonical)}`);
    if (!specific.test(c.canonical))
      out.push(
        `${external ? 'external_ref' : 'key_ref'} does not match ${JSON.stringify(c.canonical)}`,
      );
    if (external ? keyRef.test(c.canonical) : externalRef.test(c.canonical))
      out.push(`wrong regex also matches ${JSON.stringify(c.canonical)}`);
  }
  for (const c of file.text) {
    if (!c.ok) continue;
    const t = parseTextRef(c.input);
    if (!t.ok) continue;
    const formatted = formatTextRef(t.value);
    if (!textRef.test(formatted)) out.push(`text_ref does not match ${JSON.stringify(formatted)}`);
  }
  return out;
}

/** The TypeScript-only supplement (`vectors.json`). */
export interface Supplement {
  format: number;
  source: string;
  refs: {
    valid: { input: string; canonical: string; parsed?: unknown }[];
    invalid: { input: string; error: string; offset?: number }[];
  };
  text_refs: {
    valid: { input: string; ref: string; label?: string }[];
    invalid: { input: string; error: string; offset?: number }[];
  };
}

/** Fields a supplement case may assert that the export lacks. */
function extraField(c: Record<string, unknown>): boolean {
  return typeof c['offset'] === 'number';
}

/**
 * Checks the supplement against the export. A shared input is allowed only when the supplement case asserts a
 * field the export lacks (`offset`), and its canonical form or error kind must then agree with the export.
 */
export function supplementProblems(supp: Supplement, file: GrammarExport): string[] {
  const out: string[] = [];
  const groups: [string, ExportCase[], Record<string, unknown>[]][] = [
    ['refs.valid', file.parse, supp.refs.valid],
    ['refs.invalid', file.parse, supp.refs.invalid],
    ['text_refs.valid', file.text, supp.text_refs.valid],
    ['text_refs.invalid', file.text, supp.text_refs.invalid],
  ];
  for (const [name, exported, cases] of groups) {
    for (const c of cases) {
      const input = c['input'] as string;
      const at = `${name} ${JSON.stringify(input)}`;
      const shared = exported.find((e) => e.input === input);
      if (!shared) continue;
      if (!extraField(c)) {
        out.push(`${at}: duplicate of an export case without an extra field`);
        continue;
      }
      if (shared.ok) {
        const want = shared.canonical ?? shared.ref;
        const got = c['canonical'] ?? c['ref'];
        if (got !== want)
          out.push(`${at}: expected ${String(got)} disagrees with export ${String(want)}`);
      } else if (c['error'] !== mapErrorName(shared.error)) {
        out.push(`${at}: kind ${String(c['error'])} disagrees with export ${String(shared.error)}`);
      }
    }
  }
  return out;
}
