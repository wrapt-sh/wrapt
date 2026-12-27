import { describe, expect, it } from 'vitest';
import { matchMessages, matchValue } from './match.ts';

const id = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';

describe('matchValue', () => {
  it('matches equal values and fails on extra or missing keys', () => {
    expect(matchValue({ a: 1, b: [1, 2] }, { a: 1, b: [1, 2] }).ok).toBe(true);
    const extra = matchValue({ a: 1, b: 2 }, { a: 1 });
    expect(extra.ok).toBe(false);
    expect(extra.ok ? '' : extra.path).toBe('$.b');
    const missing = matchValue({ a: 1 }, { a: 1, b: 2 });
    expect(missing.ok ? '' : missing.path).toBe('$.b');
  });

  it('supports the <uuidv7> matcher', () => {
    expect(matchValue({ id }, { id: '<uuidv7>' }).ok).toBe(true);
    expect(matchValue({ id: '0190a3b4-5c6d-4e8f-9a0b-1c2d3e4f5a6b' }, { id: '<uuidv7>' }).ok).toBe(
      false,
    );
    expect(matchValue({ id: 5 }, { id: '<uuidv7>' }).ok).toBe(false);
  });

  it('supports the <iso8601> matcher', () => {
    expect(matchValue('2026-10-26T10:00:00.123Z', '<iso8601>').ok).toBe(true);
    expect(matchValue('2026-10-26T10:00:00Z', '<iso8601>').ok).toBe(true);
    expect(matchValue('yesterday', '<iso8601>').ok).toBe(false);
    expect(matchValue('2026-13-45T10:00:00Z', '<iso8601>').ok).toBe(false);
  });

  it('supports <any>: any present value, but the key must exist', () => {
    expect(matchValue({ a: { x: 1 } }, { a: '<any>' }).ok).toBe(true);
    expect(matchValue({ a: null }, { a: '<any>' }).ok).toBe(true);
    expect(matchValue({}, { a: '<any>' }).ok).toBe(false);
  });

  it('treats {$literal} as an escape for matcher-looking strings', () => {
    expect(matchValue('<any>', { $literal: '<any>' }).ok).toBe(true);
    expect(matchValue('x', { $literal: '<any>' }).ok).toBe(false);
  });

  it('distinguishes types and array lengths', () => {
    expect(matchValue('1', 1).ok).toBe(false);
    expect(matchValue([1], [1, 2]).ok).toBe(false);
    expect(matchValue(null, {}).ok).toBe(false);
  });
});

describe('matchMessages', () => {
  it('reports the path of the first mismatch', () => {
    const r = matchMessages(
      [{ type: 'track', context: { harness: { source: 'web' } } }],
      [{ type: 'track', context: { harness: { source: 'server' } } }],
    );
    expect(r.ok).toBe(false);
    if (!r.ok) {
      expect(r.path).toBe('$.messages[0].context.harness.source');
      expect(r.message).toContain('expected "server"');
      expect(r.message).toContain('got "web"');
    }
  });

  it('fails on a different message count', () => {
    const r = matchMessages([{}], []);
    expect(r.ok).toBe(false);
    if (!r.ok) expect(r.message).toMatch(/1 message.* expected 0/);
  });

  it('exact mode requires the same order, contains mode an ordered subsequence', () => {
    const a = [{ n: 1 }, { n: 2 }, { n: 3 }];
    expect(matchMessages(a, [{ n: 1 }, { n: 3 }], 'contains').ok).toBe(true);
    expect(matchMessages(a, [{ n: 3 }, { n: 1 }], 'contains').ok).toBe(false);
    expect(matchMessages(a, [{ n: 1 }, { n: 3 }], 'exact').ok).toBe(false);
  });
});
