import { describe, expect, it } from 'vitest';
import { createIdempotencyKeys, newIdempotencyKey } from './ulid.ts';

const ULID = /^[0-9A-HJKMNP-TV-Z]{26}$/;

describe('idempotency keys', () => {
  it('has ULID format', () => {
    expect(newIdempotencyKey()).toMatch(ULID);
  });

  it('is unique across many calls', () => {
    const seen = new Set(Array.from({ length: 5000 }, () => newIdempotencyKey()));
    expect(seen.size).toBe(5000);
  });

  it('encodes the time in the first ten characters', () => {
    const keys = createIdempotencyKeys({ now: () => 0 });
    expect(keys().slice(0, 10)).toBe('0000000000');
    const k2 = createIdempotencyKeys({ now: () => 1 });
    expect(k2().slice(0, 10)).toBe('0000000001');
  });

  it('is monotonic within one millisecond and across time', () => {
    let t = 1_000;
    const keys = createIdempotencyKeys({
      now: () => t,
      random: (a) => {
        a.fill(0xff);
      },
    });
    const first = keys();
    const second = keys(); // same ms with all-ones random: carries into the next value
    expect(second > first).toBe(true);
    const batch = Array.from({ length: 200 }, () => keys());
    expect([...batch].sort()).toEqual(batch);
    t = 1_001;
    expect(keys() > (batch.at(-1) ?? '')).toBe(true);
  });

  it('never goes backwards when the clock does', () => {
    let t = 5_000;
    const keys = createIdempotencyKeys({ now: () => t });
    const a = keys();
    t = 4_000;
    const b = keys();
    expect(b > a).toBe(true);
  });
});
