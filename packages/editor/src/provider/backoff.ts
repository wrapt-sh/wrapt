/** Reconnect delays: exponential from 500 ms to 30 s with ±20 % jitter (WK2a D8). */

export type BackoffOptions = {
  baseMs?: number;
  maxMs?: number;
  /** The jitter as a fraction of the step (default 0.2). */
  jitter?: number;
  /** A source of numbers in [0, 1) (default `Math.random`); injected in tests. */
  random?: () => number;
};

export type Backoff = {
  /** The delay before the next attempt; the step doubles each call. */
  next(): number;
  /** Starts again from the base (after a successful join). */
  reset(): void;
};

export function createBackoff(options: BackoffOptions = {}): Backoff {
  const base = options.baseMs ?? 500;
  const max = options.maxMs ?? 30_000;
  const jitter = options.jitter ?? 0.2;
  const random = options.random ?? Math.random;
  let attempts = 0;
  return {
    next() {
      const step = Math.min(base * 2 ** attempts, max);
      attempts = Math.min(attempts + 1, 30);
      return Math.round(step * (1 + (random() * 2 - 1) * jitter));
    },
    reset() {
      attempts = 0;
    },
  };
}
