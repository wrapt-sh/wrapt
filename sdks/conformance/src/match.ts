/** Deep equality with the vector matchers `<uuidv7>`, `<iso8601>`, `<any>` and `{$literal}`. */

export type MatchResult = { ok: true } | { ok: false; path: string; message: string };

const UUIDV7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const ISO = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$/;
const MATCHER = /^<(uuidv7|iso8601|any)>$/;

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === 'object' && v !== null && !Array.isArray(v);
}

function show(v: unknown): string {
  const s = JSON.stringify(v) as string | undefined;
  return s === undefined ? 'undefined' : s.length > 200 ? `${s.slice(0, 200)}...` : s;
}

function fail(path: string, expected: unknown, actual: unknown, note = ''): MatchResult {
  return {
    ok: false,
    path,
    message: `${path}: expected ${show(expected)}, got ${show(actual)}${note}`,
  };
}

function walk(actual: unknown, expected: unknown, path: string): MatchResult {
  if (isObject(expected) && Object.keys(expected).length === 1 && '$literal' in expected) {
    return Object.is(actual, expected.$literal) ||
      JSON.stringify(actual) === JSON.stringify(expected.$literal)
      ? { ok: true }
      : fail(path, expected.$literal, actual);
  }
  if (typeof expected === 'string') {
    const m = MATCHER.exec(expected)?.[1];
    if (m === 'any') return { ok: true };
    if (m === 'uuidv7') {
      return typeof actual === 'string' && UUIDV7.test(actual)
        ? { ok: true }
        : fail(path, expected, actual);
    }
    if (m === 'iso8601') {
      return typeof actual === 'string' && ISO.test(actual) && !Number.isNaN(Date.parse(actual))
        ? { ok: true }
        : fail(path, expected, actual);
    }
    return actual === expected ? { ok: true } : fail(path, expected, actual);
  }
  if (Array.isArray(expected)) {
    if (!Array.isArray(actual)) return fail(path, expected, actual);
    if (actual.length !== expected.length) {
      return fail(path, expected, actual, ` (length ${actual.length} vs ${expected.length})`);
    }
    for (let i = 0; i < expected.length; i++) {
      const r = walk(actual[i], expected[i], `${path}[${i}]`);
      if (!r.ok) return r;
    }
    return { ok: true };
  }
  if (isObject(expected)) {
    if (!isObject(actual)) return fail(path, expected, actual);
    for (const key of Object.keys(expected)) {
      if (!(key in actual) || actual[key] === undefined) {
        return fail(`${path}.${key}`, expected[key], undefined, ' (missing)');
      }
      const r = walk(actual[key], expected[key], `${path}.${key}`);
      if (!r.ok) return r;
    }
    for (const key of Object.keys(actual)) {
      if (!(key in expected) && actual[key] !== undefined) {
        return fail(`${path}.${key}`, undefined, actual[key], ' (unexpected key)');
      }
    }
    return { ok: true };
  }
  return actual === expected ? { ok: true } : fail(path, expected, actual);
}

/** Compares two values; extra keys on either side fail. The root path is `$`. */
export function matchValue(actual: unknown, expected: unknown): MatchResult {
  return walk(actual, expected, '$');
}

/**
 * Compares decoded messages with a vector's `expect.messages`. `exact` (default) needs the same
 * messages in the same order; `contains` needs the expected ones as an ordered subsequence.
 */
export function matchMessages(
  actual: readonly unknown[],
  expected: readonly unknown[],
  mode: 'exact' | 'contains' = 'exact',
): MatchResult {
  if (mode === 'exact') {
    if (actual.length !== expected.length) {
      return {
        ok: false,
        path: '$.messages',
        message: `$.messages: got ${actual.length} message(s), expected ${expected.length}`,
      };
    }
    for (let i = 0; i < expected.length; i++) {
      const r = walk(actual[i], expected[i], `$.messages[${i}]`);
      if (!r.ok) return r;
    }
    return { ok: true };
  }
  let from = 0;
  for (let i = 0; i < expected.length; i++) {
    let found = false;
    let last: MatchResult = { ok: true };
    for (let j = from; j < actual.length; j++) {
      const r = walk(actual[j], expected[i], `$.messages[${j}]`);
      if (r.ok) {
        from = j + 1;
        found = true;
        break;
      }
      last = r;
    }
    if (!found) {
      return {
        ok: false,
        path: `$.expected[${i}]`,
        message: `$.expected[${i}]: no matching message at or after index ${from}${
          last.ok ? '' : ` (last: ${last.message})`
        }`,
      };
    }
  }
  return { ok: true };
}
