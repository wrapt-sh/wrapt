/**
 * Fractional ordering keys: a port of `generateKeyBetween` and `generateNKeysBetween` from
 * `fractional-indexing` 4.0.0 (CC0) with the default base-62 alphabet, identical to
 * `wrapt_core::rank` (crates/platform/core/src/rank.rs). Keys compare as plain strings.
 */

const DIGITS = '0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz';
const HEADS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz';
const SMALLEST = 'A00000000000000000000000000';
const KEY_PATTERN = /^[0-9A-Za-z]+$/;

export class RankError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'RankError';
  }
}

function integerLength(head: string): number | undefined {
  if (head >= 'a' && head <= 'z') return head.charCodeAt(0) - 'a'.charCodeAt(0) + 2;
  if (head >= 'A' && head <= 'Z') return 'Z'.charCodeAt(0) - head.charCodeAt(0) + 2;
  return undefined;
}

/** Whether `key` is a valid default-alphabet ordering key. */
export function isValidRank(key: string): boolean {
  const len = integerLength(key.charAt(0));
  if (len === undefined || key.length < len || key === SMALLEST) return false;
  if (!KEY_PATTERN.test(key)) return false;
  return key.length === len || !key.endsWith('0');
}

function integerPart(key: string): string {
  const len = integerLength(key.charAt(0));
  if (len === undefined || key.length < len) throw new RankError(`invalid order key: ${key}`);
  return key.slice(0, len);
}

function digitIndex(char: string | undefined, fallback: number): number {
  if (char === undefined) return fallback;
  const index = DIGITS.indexOf(char);
  return index < 0 ? fallback : index;
}

// `a` is a fraction, `b` is a fraction or null (no upper bound); a < b when b is present.
function midpoint(aIn: string, bIn: string | null): string {
  let a = aIn;
  let b = bIn;
  let result = '';
  for (;;) {
    if (b !== null) {
      let common = 0;
      while ((a.charAt(common) || '0') === b.charAt(common) && common < b.length) common += 1;
      if (common > 0) {
        result += b.slice(0, common);
        a = a.slice(common);
        b = b.slice(common);
        continue;
      }
    }
    const digitA = digitIndex(a.length > 0 ? a.charAt(0) : undefined, 0);
    const digitB = b !== null ? digitIndex(b.charAt(0), DIGITS.length) : DIGITS.length;
    if (digitB - digitA > 1) {
      // Math.round of a positive half rounds up.
      return result + DIGITS.charAt(Math.ceil((digitA + digitB) / 2));
    }
    if (b !== null && b.length > 1) return result + b.charAt(0);
    result += DIGITS.charAt(digitA);
    a = a.slice(1);
    b = null;
  }
}

function stepInteger(integer: string, increment: boolean): string | null {
  const chars = integer.split('');
  for (let i = chars.length - 1; i >= 1; i -= 1) {
    const digit = DIGITS.indexOf(chars[i] ?? '');
    if (increment && digit + 1 < DIGITS.length) {
      chars[i] = DIGITS.charAt(digit + 1);
      return chars.join('');
    }
    if (!increment && digit > 0) {
      chars[i] = DIGITS.charAt(digit - 1);
      return chars.join('');
    }
    chars[i] = increment ? '0' : 'z';
  }
  const headIndex = HEADS.indexOf(chars[0] ?? '');
  const next = increment ? headIndex + 1 : headIndex - 1;
  if (headIndex < 0 || next < 0 || next >= HEADS.length) return null;
  const head = HEADS.charAt(next);
  const len = integerLength(head);
  if (len === undefined) return null;
  const rest = chars.slice(1);
  while (rest.length < len - 1) rest.push(increment ? '0' : 'z');
  return head + rest.slice(0, len - 1).join('');
}

/**
 * A key strictly between the bounds (`null` or `undefined` means unbounded). Reversed bounds are
 * swapped like npm 4.0.0; without bounds the key is `a0`. Throws a RankError for invalid or equal
 * keys.
 */
export function generateKeyBetween(
  lower: string | null | undefined,
  upper: string | null | undefined,
): string {
  let a = lower ?? null;
  let b = upper ?? null;
  for (const key of [a, b]) {
    if (key !== null && !isValidRank(key)) throw new RankError(`invalid order key: ${key}`);
  }
  if (a !== null && b !== null) {
    if (a === b) throw new RankError('equal order keys');
    if (a > b) [a, b] = [b, a];
  }
  if (a === null && b === null) return 'a0';
  if (a === null && b !== null) {
    const ib = integerPart(b);
    if (ib === SMALLEST) return ib + midpoint('', b.slice(ib.length));
    if (ib < b) return ib;
    const res = stepInteger(ib, false);
    if (res === null) throw new RankError('exhausted order key integer range');
    return res;
  }
  if (a !== null && b === null) {
    const ia = integerPart(a);
    return stepInteger(ia, true) ?? ia + midpoint(a.slice(ia.length), null);
  }
  if (a === null || b === null) throw new RankError('unreachable');
  const ia = integerPart(a);
  const ib = integerPart(b);
  const fa = a.slice(ia.length);
  if (ia === ib) return ia + midpoint(fa, b.slice(ib.length));
  const next = stepInteger(ia, true);
  if (next === null) throw new RankError('exhausted order key integer range');
  if (next < b) return next;
  return ia + midpoint(fa, null);
}

/** `n` strictly increasing keys inside the open interval, npm's algorithm. */
export function generateNKeysBetween(
  lower: string | null | undefined,
  upper: string | null | undefined,
  n: number,
): string[] {
  const a = lower ?? null;
  const b = upper ?? null;
  if (n <= 0) return [];
  if (n === 1) return [generateKeyBetween(a, b)];
  if (b === null) {
    let c = generateKeyBetween(a, b);
    const result = [c];
    for (let i = 1; i < n; i += 1) {
      c = generateKeyBetween(c, b);
      result.push(c);
    }
    return result;
  }
  if (a === null) {
    let c = generateKeyBetween(a, b);
    const result = [c];
    for (let i = 1; i < n; i += 1) {
      c = generateKeyBetween(a, c);
      result.push(c);
    }
    result.reverse();
    return result;
  }
  const mid = Math.floor(n / 2);
  const c = generateKeyBetween(a, b);
  return [...generateNKeysBetween(a, c, mid), c, ...generateNKeysBetween(c, b, n - mid - 1)];
}

/** What the ordering helpers need from an item. */
export interface RankedItem {
  id: string;
  z: string;
}

/** Plain code-unit string comparison, like Postgres `COLLATE "C"` for ASCII keys. */
export function compareKeys(a: string, b: string): number {
  if (a < b) return -1;
  return a > b ? 1 : 0;
}

/** The one comparator: order by rank `z`, ties broken by item id (ADR-0101 plan section 3a). */
export function compareRank(a: RankedItem, b: RankedItem): number {
  return compareKeys(a.z, b.z) || compareKeys(a.id, b.id);
}

/**
 * Given items sorted by `(z, id)`, returns fresh distinct keys for every item that shares its
 * rank with a neighbour. Each tied run gets keys strictly between the previous and the next
 * distinct rank, in `(z, id)` order, so the visual order does not change. Items that are not
 * tied are absent from the result.
 */
export function rebalanceTies(sorted: readonly RankedItem[]): Map<string, string> {
  const result = new Map<string, string>();
  // The key the previous item ends up with (its new key when it was re-ranked): the lower bound
  // of the next run, so adjacent tied runs get disjoint, increasing intervals.
  let previous: string | undefined;
  let start = 0;
  while (start < sorted.length) {
    let end = start + 1;
    while (end < sorted.length && sorted[end]?.z === sorted[start]?.z) end += 1;
    if (end - start > 1) {
      const after = sorted[end]?.z;
      const lower = previous !== undefined && isValidRank(previous) ? previous : null;
      const upper = after !== undefined && isValidRank(after) ? after : null;
      const keys = generateNKeysBetween(lower, upper, end - start);
      for (let i = 0; i < keys.length; i += 1) {
        const item = sorted[start + i];
        const key = keys[i];
        if (item && key !== undefined) result.set(item.id, key);
      }
      previous = keys[keys.length - 1];
    } else {
      previous = sorted[start]?.z;
    }
    start = end;
  }
  return result;
}
