/** Response classification, Retry-After parsing and backoff (D2). */

export type StatusClass = 'success' | 'retry' | 'drop';

export const MAX_RETRY_AFTER_MS = 300_000;

export function classifyStatus(status: number | 'network'): StatusClass {
  if (status === 'network') return 'retry';
  if (status >= 200 && status < 300) return 'success';
  if (status === 429 || status >= 500) return 'retry';
  return 'drop'; // 400, 401, 413 and every other 3xx/4xx are permanent
}

/** Milliseconds to wait, from seconds or an HTTP date; capped at 300 s; undefined if unusable. */
export function parseRetryAfter(
  header: string | null | undefined,
  now: number = Date.now(),
): number | undefined {
  if (header === null || header === undefined) return undefined;
  const v = header.trim();
  if (v === '') return undefined;
  if (/^\d+$/.test(v)) return Math.min(Number(v) * 1000, MAX_RETRY_AFTER_MS);
  if (/^-/.test(v)) return undefined;
  const at = Date.parse(v);
  if (Number.isNaN(at)) return undefined;
  return Math.min(Math.max(at - now, 0), MAX_RETRY_AFTER_MS);
}

export interface BackoffOptions {
  baseMs: number;
  capMs: number;
  random?: () => number;
}

/** Exponential backoff with full jitter: random(0..1) * min(cap, base * 2^attempt). */
export function backoffDelay(attempt: number, opts: BackoffOptions): number {
  const random = opts.random ?? Math.random;
  const exp = Math.min(Math.max(attempt, 0), 30);
  const ceiling = Math.min(opts.capMs, opts.baseMs * 2 ** exp);
  return Math.floor(random() * ceiling);
}
