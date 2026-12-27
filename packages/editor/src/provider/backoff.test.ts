import { describe, expect, it } from 'vitest';
import { createBackoff } from './backoff.ts';

/** A deterministic "random" sequence. */
const seq = (...values: number[]): (() => number) => {
  let i = 0;
  return () => values[i++ % values.length] ?? 0.5;
};

describe('backoff', () => {
  it('doubles from 500 ms to 30 s without jitter at the middle of the range', () => {
    const backoff = createBackoff({ random: () => 0.5 });
    const delays = Array.from({ length: 9 }, () => backoff.next());
    expect(delays).toEqual([500, 1000, 2000, 4000, 8000, 16000, 30000, 30000, 30000]);
  });

  it('keeps jitter within plus or minus 20 percent of the step', () => {
    const low = createBackoff({ random: () => 0 });
    const high = createBackoff({ random: () => 1 });
    expect(low.next()).toBe(400);
    expect(high.next()).toBe(600);
    expect(low.next()).toBe(800);
    expect(high.next()).toBe(1200);
    for (let i = 0; i < 10; i += 1) {
      expect(low.next()).toBeGreaterThanOrEqual(0.8 * 500);
      expect(high.next()).toBeLessThanOrEqual(1.2 * 30000);
    }
  });

  it('uses the injected random source in order', () => {
    const backoff = createBackoff({ random: seq(0.25, 0.75) });
    expect(backoff.next()).toBe(450);
    expect(backoff.next()).toBe(1100);
  });

  it('resets after a successful join', () => {
    const backoff = createBackoff({ random: () => 0.5 });
    backoff.next();
    backoff.next();
    backoff.reset();
    expect(backoff.next()).toBe(500);
  });

  it('takes the base, maximum and jitter as options', () => {
    const backoff = createBackoff({ baseMs: 100, maxMs: 250, jitter: 0, random: () => 0.9 });
    expect([backoff.next(), backoff.next(), backoff.next()]).toEqual([100, 200, 250]);
  });
});
