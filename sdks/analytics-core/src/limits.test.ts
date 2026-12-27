import { describe, expect, it } from 'vitest';
import {
  MAX_BROWSER_REQUEST_BYTES,
  MAX_MESSAGES_PER_REQUEST,
  MAX_MESSAGE_BYTES,
  MAX_SERVER_BATCH_BYTES,
  byteLength,
  splitIntoRequests,
} from './limits.ts';

const envelope = (msgs: unknown[]): number =>
  new TextEncoder().encode(JSON.stringify({ batch: msgs, sentAt: 'X' })).length;

describe('limits', () => {
  it('exposes the ADR constants', () => {
    expect(MAX_MESSAGE_BYTES).toBe(32_000);
    expect(MAX_SERVER_BATCH_BYTES).toBe(512 * 1024);
    expect(MAX_BROWSER_REQUEST_BYTES).toBe(60_000);
    expect(MAX_MESSAGES_PER_REQUEST).toBe(2500);
  });

  it('measures UTF-8 bytes, not UTF-16 units', () => {
    expect(byteLength('abc')).toBe(3);
    expect(byteLength('é')).toBe(2);
    expect(byteLength('日本')).toBe(6);
    expect(byteLength('😀')).toBe(4);
  });

  it('rejects a single message above 32,000 bytes and keeps one at the limit', () => {
    const fits = { n: 'a'.repeat(MAX_MESSAGE_BYTES - JSON.stringify({ n: '' }).length) };
    expect(byteLength(JSON.stringify(fits))).toBe(MAX_MESSAGE_BYTES);
    const big = { n: 'a'.repeat(MAX_MESSAGE_BYTES) };
    const r = splitIntoRequests([fits, big], {
      maxBytes: MAX_SERVER_BATCH_BYTES,
      maxCount: MAX_MESSAGES_PER_REQUEST,
      envelopeBytes: 40,
    });
    expect(r.dropped).toEqual([big]);
    expect(r.requests).toEqual([[fits]]);
  });

  it('splits by count', () => {
    const msgs = Array.from({ length: 5200 }, (_, i) => ({ i }));
    const r = splitIntoRequests(msgs, {
      maxBytes: MAX_SERVER_BATCH_BYTES * 10,
      maxCount: MAX_MESSAGES_PER_REQUEST,
      envelopeBytes: 40,
    });
    expect(r.requests.map((x) => x.length)).toEqual([2500, 2500, 200]);
    expect(r.requests.flat()).toEqual(msgs);
  });

  it('splits by bytes so every serialised request stays within the budget', () => {
    const msgs = Array.from({ length: 40 }, (_, i) => ({ i, p: 'x'.repeat(5000) }));
    const sentAtEnvelope = 40;
    const r = splitIntoRequests(msgs, {
      maxBytes: MAX_BROWSER_REQUEST_BYTES,
      maxCount: MAX_MESSAGES_PER_REQUEST,
      envelopeBytes: sentAtEnvelope,
    });
    expect(r.requests.length).toBeGreaterThan(1);
    for (const req of r.requests) {
      expect(envelope(req)).toBeLessThanOrEqual(MAX_BROWSER_REQUEST_BYTES);
    }
    expect(r.requests.flat()).toEqual(msgs);
  });

  it('is exact at the boundary with multibyte strings', () => {
    // each message serialises to the same size; 3-byte characters make bytes != chars
    const mk = (i: number) => ({ i: i % 10, t: '日'.repeat(1000) });
    const msgs = Array.from({ length: 30 }, (_, i) => mk(i));
    const one = byteLength(JSON.stringify(msgs[0]));
    const env = 40;
    // budget fits exactly 4 messages (commas included) and not 5
    const maxBytes = env + 4 * one + 3;
    const r = splitIntoRequests(msgs, { maxBytes, maxCount: 100, envelopeBytes: env });
    expect(r.requests[0]?.length).toBe(4);
    for (const req of r.requests) {
      const size =
        env + req.reduce((s, m) => s + byteLength(JSON.stringify(m)), 0) + req.length - 1;
      expect(size).toBeLessThanOrEqual(maxBytes);
    }
    const tight = splitIntoRequests(msgs, {
      maxBytes: maxBytes - 1,
      maxCount: 100,
      envelopeBytes: env,
    });
    expect(tight.requests[0]?.length).toBe(3);
  });

  it('drops a message that cannot fit an otherwise empty request', () => {
    const m = { p: 'y'.repeat(500) };
    const r = splitIntoRequests([m], { maxBytes: 100, maxCount: 10, envelopeBytes: 40 });
    expect(r.requests).toEqual([]);
    expect(r.dropped).toEqual([m]);
  });

  it('returns nothing for no messages', () => {
    expect(splitIntoRequests([], { maxBytes: 100, maxCount: 10, envelopeBytes: 0 })).toEqual({
      requests: [],
      dropped: [],
    });
  });
});
