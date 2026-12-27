import { describe, expect, it } from 'vitest';
import { uuidv7, UUID_RE } from './uuid.ts';

describe('uuidv7', () => {
  it('has version 7, variant 10 and the 48-bit ms prefix', () => {
    const now = 1_760_000_000_123;
    const id = uuidv7(now);
    expect(id).toMatch(UUID_RE);
    expect(id[14]).toBe('7');
    expect('89ab').toContain(id[19]);
    const hex = id.replace(/-/g, '').slice(0, 12);
    expect(parseInt(hex, 16)).toBe(now);
  });

  it('is strictly increasing within the same millisecond and across them', () => {
    const ids: string[] = [];
    for (let i = 0; i < 5000; i++) ids.push(uuidv7(1_760_000_000_000));
    ids.push(uuidv7(1_760_000_000_001));
    const sorted = [...ids].sort();
    expect(ids).toEqual(sorted);
    expect(new Set(ids).size).toBe(ids.length);
  });

  it('stays monotonic when the clock moves backwards', () => {
    const a = uuidv7(1_760_000_005_000);
    const b = uuidv7(1_760_000_004_000);
    expect(b > a).toBe(true);
  });

  it('uses the current time by default', () => {
    const before = Date.now();
    const id = uuidv7();
    const ts = parseInt(id.replace(/-/g, '').slice(0, 12), 16);
    expect(ts).toBeGreaterThanOrEqual(before);
    expect(ts).toBeLessThanOrEqual(Date.now() + 5000);
  });
});
