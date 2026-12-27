import { describe, expect, it } from 'vitest';
import { backoffDelay, classifyStatus, parseRetryAfter, MAX_RETRY_AFTER_MS } from './retry.ts';

describe('classifyStatus', () => {
  it('classifies per D2', () => {
    for (const s of [200, 201, 202, 204, 299]) expect(classifyStatus(s)).toBe('success');
    for (const s of [400, 401, 413]) expect(classifyStatus(s)).toBe('drop');
    for (const s of [429, 503, 500, 502, 504]) expect(classifyStatus(s)).toBe('retry');
    expect(classifyStatus('network')).toBe('retry');
  });
  it('drops other client errors and retries unknown server errors', () => {
    expect(classifyStatus(404)).toBe('drop');
    expect(classifyStatus(403)).toBe('drop');
    expect(classifyStatus(599)).toBe('retry');
    expect(classifyStatus(302)).toBe('drop');
  });
});

describe('parseRetryAfter', () => {
  const now = Date.parse('2026-10-26T10:00:00Z');
  it('parses seconds', () => {
    expect(parseRetryAfter('1', now)).toBe(1000);
    expect(parseRetryAfter(' 30 ', now)).toBe(30_000);
    expect(parseRetryAfter('0', now)).toBe(0);
  });
  it('parses HTTP dates', () => {
    expect(parseRetryAfter('Mon, 26 Oct 2026 10:00:10 GMT', now)).toBe(10_000);
  });
  it('clamps past dates to zero', () => {
    expect(parseRetryAfter('Mon, 26 Oct 2026 09:00:00 GMT', now)).toBe(0);
  });
  it('caps at 300 seconds', () => {
    expect(MAX_RETRY_AFTER_MS).toBe(300_000);
    expect(parseRetryAfter('99999', now)).toBe(300_000);
    expect(parseRetryAfter('Tue, 27 Oct 2026 10:00:00 GMT', now)).toBe(300_000);
  });
  it('returns undefined for absent or invalid values', () => {
    expect(parseRetryAfter(undefined, now)).toBeUndefined();
    expect(parseRetryAfter(null, now)).toBeUndefined();
    expect(parseRetryAfter('', now)).toBeUndefined();
    expect(parseRetryAfter('soon', now)).toBeUndefined();
    expect(parseRetryAfter('-5', now)).toBeUndefined();
  });
});

describe('backoffDelay', () => {
  const opts = { baseMs: 1000, capMs: 30_000 };
  it('is exponential with full jitter', () => {
    expect(backoffDelay(0, { ...opts, random: () => 1 })).toBe(1000);
    expect(backoffDelay(1, { ...opts, random: () => 1 })).toBe(2000);
    expect(backoffDelay(3, { ...opts, random: () => 1 })).toBe(8000);
    expect(backoffDelay(3, { ...opts, random: () => 0.5 })).toBe(4000);
    expect(backoffDelay(3, { ...opts, random: () => 0 })).toBe(0);
  });
  it('caps and never overflows', () => {
    expect(backoffDelay(10, { ...opts, random: () => 1 })).toBe(30_000);
    expect(backoffDelay(5000, { ...opts, random: () => 1 })).toBe(30_000);
  });
  it('stays within [0, cap] with the default random', () => {
    for (let i = 0; i < 200; i++) {
      const d = backoffDelay(i % 12, opts);
      expect(d).toBeGreaterThanOrEqual(0);
      expect(d).toBeLessThanOrEqual(30_000);
    }
  });
});
