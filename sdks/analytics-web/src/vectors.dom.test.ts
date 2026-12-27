import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { UUID_RE, type Choice, type JsonObject } from '@wrapt/analytics-core';
import { makeRig, type Rig } from './testing.ts';

// A small matcher of the README's rules. `@wrapt/analytics-conformance` resolves its vector directory
// with `new URL('.', import.meta.url)`, which jsdom's URL breaks, so this file reads the JSON itself;
// the browser suite (G5) uses the shared matcher.
interface Vector {
  name: string;
  policy: { mode: 'consent_required' | 'exempt_measurement' | 'full'; version: number };
  config?: Record<string, unknown>;
  page?: { url?: string; cookies?: Record<string, string>; gpc?: boolean };
  calls: { method: string; args: unknown[] }[];
  expect: { messages: unknown[]; match?: 'exact' | 'contains' };
}

function matches(actual: unknown, expected: unknown): boolean {
  if (typeof expected === 'string') {
    if (expected === '<any>') return actual !== undefined;
    if (expected === '<uuidv7>')
      return typeof actual === 'string' && UUID_RE.test(actual) && actual[14] === '7';
    if (expected === '<iso8601>')
      return typeof actual === 'string' && /^\d{4}-\d\d-\d\dT[\d:.]+Z$/.test(actual);
    return actual === expected;
  }
  if (Array.isArray(expected)) {
    return (
      Array.isArray(actual) &&
      actual.length === expected.length &&
      expected.every((e, i) => matches(actual[i], e))
    );
  }
  if (expected && typeof expected === 'object') {
    if (!actual || typeof actual !== 'object') return false;
    const a = actual as Record<string, unknown>;
    const e = expected as Record<string, unknown>;
    const keys = new Set([...Object.keys(a), ...Object.keys(e)]);
    for (const k of keys) if (!(k in e && k in a && matches(a[k], e[k]))) return false;
    return true;
  }
  return actual === expected;
}

function matchAll(actual: unknown[], expected: unknown[], mode: 'exact' | 'contains'): boolean {
  if (mode === 'exact')
    return actual.length === expected.length && expected.every((e, i) => matches(actual[i], e));
  let i = 0;
  for (const a of actual) if (i < expected.length && matches(a, expected[i])) i++;
  return i === expected.length;
}

const dir = join(import.meta.dirname, '..', '..', 'conformance', 'vectors', 'web');
const vectors = readdirSync(dir)
  .filter((f) => f.endsWith('.json'))
  .map((f) => JSON.parse(readFileSync(join(dir, f), 'utf8')) as Vector);

let rig: Rig | undefined;
afterEach(() => {
  rig?.dispose();
  vi.useRealTimers();
});

describe('web conformance vectors (jsdom, fake fetch)', () => {
  for (const v of vectors) {
    it(v.name, async () => {
      vi.useFakeTimers();
      vi.setSystemTime(new Date('2026-10-26T10:00:00Z'));
      rig = makeRig({
        policy: v.policy,
        url: v.page?.url ?? '/',
        cookies: v.page?.cookies ?? {},
        gpc: v.page?.gpc === true,
        init: { ...v.config },
      });
      const { hx } = rig;
      for (const c of v.calls) {
        const a = c.args;
        switch (c.method) {
          case 'track':
            hx.track(a[0] as string, a[1] as JsonObject | undefined);
            break;
          case 'page':
            hx.page(a[0] as JsonObject | undefined);
            break;
          case 'identify':
            hx.identify(a[0] as string, a[1] as JsonObject | undefined);
            break;
          case 'group':
            hx.group(a[0] as string, a[1] as string, a[2] as JsonObject | undefined);
            break;
          case 'consent':
            hx.consent(a[0] as Choice);
            break;
          case 'reset':
            hx.reset();
            break;
          case 'flush':
            await hx.flush();
            break;
        }
      }
      await hx.flush();
      const ok = matchAll(rig.messages(), v.expect.messages, v.expect.match ?? 'exact');
      expect(ok, JSON.stringify(rig.messages(), null, 1)).toBe(true);
    });
  }
});
