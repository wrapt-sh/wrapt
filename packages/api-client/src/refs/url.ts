import { formatRef, parseRef, type Ref } from './grammar.ts';

export interface RefUrlOptions {
  /** A moment in a recording, in whole seconds. Anything but a non-negative integer is dropped. */
  t?: number;
  /** Makes the URL absolute, e.g. `https://wrapt.example`. A trailing slash is ignored. */
  origin?: string;
}

/** The segment `/r/` answers "Not found" for. */
const NOT_FOUND = '-';

/** `.`, `..` and their percent-encoded forms: the URL parser would normalise these away. */
const DOT_SEGMENT = /^(?:\.|%2e){1,2}$/i;

/** Percent-encodes everything outside the characters a canonical ref uses (`/` stays literal). */
function encodePath(path: string): string {
  return path.replace(/[^A-Za-z0-9_.:@/-]/gu, (c) => encodeURIComponent(c));
}

function isDotSegment(segment: string): boolean {
  return segment === '' || DOT_SEGMENT.test(segment);
}

/** The path after `/r/` and the hash (a fragment anchor), for a ref or for text that is not one. */
function target(ref: Ref | string): { path: string; hash: string } {
  const parsed = typeof ref === 'string' ? parseRef(ref) : { ok: true as const, value: ref };
  if (!parsed.ok) {
    // Not canonicalised: one percent-encoded segment, so the link still reaches `/r/` and gets "Not found".
    const input = ref as string;
    return { path: isDotSegment(input) ? NOT_FOUND : encodeURIComponent(input), hash: '' };
  }
  const value = parsed.value;
  const anchor = value.type === 'key' ? value.anchor : undefined;
  const hash = anchor?.type === 'fragment' ? `#${encodePath(anchor.fragment)}` : '';
  const canonical = formatRef(anchor?.type === 'fragment' ? withoutAnchor(value) : value);
  const path = encodePath(canonical);
  return { path: path.split('/').some(isDotSegment) ? NOT_FOUND : path, hash };
}

function withoutAnchor(ref: Ref): Ref {
  if (ref.type !== 'key') return ref;
  const copy = { ...ref };
  delete copy.anchor;
  return copy;
}

/**
 * The shell URL for a reference (contract C17): `/r/T-205`, `/r/L-3/run-42`, `/r/M-41@01:40`,
 * `/r/M-41#u-311`, `/r/stripe:acme:cus_123`. Never throws, so a bad ref in data cannot crash a page.
 */
export function refUrl(ref: Ref | string, options: RefUrlOptions = {}): string {
  try {
    const { path, hash } = target(ref);
    const t = options.t;
    const query =
      typeof t === 'number' && Number.isSafeInteger(t) && t >= 0 ? `?t=${String(t)}` : '';
    const origin = (options.origin ?? '').replace(/\/+$/, '');
    return `${origin}/r/${path}${query}${hash}`;
  } catch {
    return `${(options.origin ?? '').replace(/\/+$/, '')}/r/${NOT_FOUND}`;
  }
}
