import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Message } from '@wrapt/analytics-core';
import { makeRig, type Rig } from './testing.ts';

const ID = '0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b';
const full = { mode: 'full', version: 1 } as const;
let rig: Rig;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-26T10:00:00Z'));
});
afterEach(() => {
  rig.dispose();
  vi.useRealTimers();
});

const names = (ms: Message[]): (string | undefined)[] => ms.map((m) => m.event ?? m.type);

describe('batching', () => {
  it('flushes after 2 s', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
    rig.hx.track('a');
    await vi.advanceTimersByTimeAsync(1999);
    expect(rig.sent).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(rig.sent).toHaveLength(1);
    expect(names(rig.messages())).toEqual(['page', 'a']);
  });

  it('flushes at 10 messages', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
    for (let i = 0; i < 9; i++) rig.hx.track(`e_${i}`); // page + 9 = 10
    await Promise.resolve();
    expect(rig.sent).toHaveLength(1);
    expect(rig.messages()).toHaveLength(10);
  });

  it('posts text/plain with the key in the body, to {apiHost}/e, with credentials', async () => {
    rig = makeRig({
      policy: full,
      cookies: { _hx_id: ID },
      init: { apiHost: 'https://shop.example/_hx/' },
    });
    await rig.hx.flush();
    const [s] = rig.sent as [(typeof rig.sent)[number]];
    expect(s.url).toBe('https://shop.example/_hx/e');
    expect(s.init?.method).toBe('POST');
    expect(s.init?.headers).toEqual({ 'Content-Type': 'text/plain' });
    expect(s.init?.credentials).toBe('include');
    expect(Object.keys(s.body)).toEqual(['writeKey', 'sentAt', 'batch']);
    expect(s.body.writeKey).toBe('pk_test_example');
    expect(s.body.sentAt).toBe('2026-10-26T10:00:00.000Z');
  });

  it('defaults apiHost to /_hx', async () => {
    rig = makeRig({ policy: full });
    await rig.hx.flush();
    expect(rig.sent[0]?.url).toBe('/_hx/e');
  });

  it('debug flushes every message immediately and sets context.harness.debug', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
    await rig.hx.flush();
    rig.hx.debug(true);
    rig.hx.track('now');
    await Promise.resolve();
    const last = rig.sent.at(-1);
    expect(last?.body.batch).toHaveLength(1);
    expect(last?.body.batch[0]?.context.harness?.debug).toBe(true);
    expect(rig.console.debug.length).toBeGreaterThan(0);
  });
});

describe('splitting and limits', () => {
  it('splits requests at 60,000 bytes', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
    const big = 'x'.repeat(9000);
    for (let i = 0; i < 12; i++) rig.hx.track(`big_${i}`, { big });
    await rig.hx.flush();
    expect(rig.sent.length).toBeGreaterThan(1);
    for (const s of rig.sent)
      expect(new TextEncoder().encode(s.raw).length).toBeLessThanOrEqual(60_000);
    expect(rig.messages().filter((m) => m.event?.startsWith('big_'))).toHaveLength(12);
  });

  it('drops a message above 32 KB and logs it in debug', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
    rig.hx.debug(true);
    await rig.hx.flush();
    rig.hx.track('huge', { blob: 'y'.repeat(40_000) });
    rig.hx.track('small');
    await rig.hx.flush();
    expect(rig.messages().map((m) => m.event)).toContain('small');
    expect(rig.messages().map((m) => m.event)).not.toContain('huge');
    expect(rig.console.debug.flat().join(' ')).toContain('dropped oversized');
  });
});

describe('retry', () => {
  it('retries 503 with backoff and delivers', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, env: { random: () => 0.999 } });
    rig.respond.next = [503];
    rig.hx.track('a');
    await rig.hx.flush();
    expect(rig.sent).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(998);
    expect(rig.sent).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(2);
    expect(rig.sent).toHaveLength(2);
    expect(rig.sent[1]?.body.batch.map((m) => m.messageId)).toEqual(
      rig.sent[0]?.body.batch.map((m) => m.messageId),
    );
  });

  it('honours Retry-After on 429', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, env: { random: () => 0 } });
    rig.respond.next = [{ status: 429, headers: { 'Retry-After': '7' } }];
    await rig.hx.flush();
    await vi.advanceTimersByTimeAsync(6900);
    expect(rig.sent).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(200);
    expect(rig.sent).toHaveLength(2);
  });

  it('M3: new events do not bypass a pending Retry-After', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, env: { random: () => 0 } });
    rig.respond.next = [{ status: 429, headers: { 'Retry-After': '300' } }];
    for (let i = 0; i < 9; i += 1) rig.hx.track(`e${i}`); // 9 + the init page = 10: sent at once
    await vi.advanceTimersByTimeAsync(0);
    expect(rig.sent).toHaveLength(1);
    expect(rig.sent[0]?.body.batch).toHaveLength(10);
    for (let n = 1; n <= 10; n += 1) {
      rig.hx.track(`new${n}`);
      await vi.advanceTimersByTimeAsync(0);
    }
    await vi.advanceTimersByTimeAsync(2500); // the flush interval passes too
    expect(rig.sent).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(300_000);
    const ids = rig.sent.slice(1).flatMap((s) => s.body.batch.map((m) => m.event ?? m.type));
    expect(ids).toHaveLength(20);
    expect(ids).toContain('new10');
  });

  it('A2-5: different Retry-After deadlines neither spin zero-delay timers nor delay the release', async () => {
    const delays: number[] = [];
    let zero = 0;
    rig = makeRig({
      policy: full,
      cookies: { _hx_id: ID },
      env: {
        random: () => 0,
        // a runaway zero-delay loop is cut off here so that a regression fails instead of hanging
        setTimeout: (fn, ms) => {
          delays.push(ms);
          if (ms <= 0 && ++zero > 50) return undefined;
          return globalThis.setTimeout(fn, ms);
        },
      },
    });
    const big = 'x'.repeat(9000);
    rig.respond.next = [
      { status: 429, headers: { 'Retry-After': '1' } },
      { status: 429, headers: { 'Retry-After': '30' } },
    ];
    // page + 9 = 10 messages: sent at once, split into two requests that get different deadlines
    for (let i = 0; i < 9; i++) rig.hx.track(`big_${i}`, { big });
    await vi.advanceTimersByTimeAsync(0);
    expect(rig.sent).toHaveLength(2);
    const before = delays.length;
    await vi.advanceTimersByTimeAsync(1500); // past the first deadline, before the second
    expect(delays.slice(before).filter((ms) => ms <= 0)).toEqual([]);
    expect(rig.sent).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(27_000); // 28.5 s: still blocked
    expect(rig.sent).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(1600); // past the 30 s release
    const resent = rig.sent.slice(2).flatMap((x) => x.body.batch);
    expect(resent).toHaveLength(10);
    expect(new Set(resent.map((m) => m.messageId)).size).toBe(10);
    await vi.advanceTimersByTimeAsync(5000);
    expect(rig.sent.slice(2).flatMap((x) => x.body.batch)).toHaveLength(10);
  });

  it('retries a network error', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, env: { random: () => 0 } });
    rig.respond.next = [0];
    await rig.hx.flush();
    await vi.advanceTimersByTimeAsync(100);
    expect(rig.sent).toHaveLength(2);
  });

  for (const status of [400, 401, 413]) {
    it(`drops on ${status}`, async () => {
      rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
      rig.respond.next = [status];
      await rig.hx.flush();
      await vi.advanceTimersByTimeAsync(120_000);
      expect(rig.sent).toHaveLength(1);
    });
  }

  it('gives up after 10 attempts', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, env: { random: () => 0.5 } });
    rig.respond.fallback = 503;
    await rig.hx.flush();
    await vi.advanceTimersByTimeAsync(10 * 60_000);
    expect(rig.sent).toHaveLength(10);
  });
});

describe('unload', () => {
  it('sends $pageleave then the beacon, one request per chunk', () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
    rig.hx.track('a');
    window.dispatchEvent(new Event('pagehide'));
    expect(rig.sent).toHaveLength(1);
    expect(rig.sent[0]?.via).toBe('beacon');
    expect(names(rig.messages())).toEqual(['page', 'a', '$pageleave']);
    expect(rig.sent[0]?.url).toBe('/_hx/e');
  });

  it('falls back to fetch keepalive when the beacon returns false, then persists', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, beacon: false });
    rig.respond.next = [503];
    rig.hx.track('a');
    window.dispatchEvent(new Event('pagehide'));
    await Promise.resolve();
    expect(rig.sent[0]?.via).toBe('fetch');
    expect(rig.sent[0]?.keepalive).toBe(true);
    await vi.advanceTimersByTimeAsync(0);
    const stored = JSON.parse(localStorage.getItem('_hx_q') ?? '[]') as Message[];
    expect(stored.map((m) => m.event ?? m.type)).toEqual(['page', 'a', '$pageleave']);
  });

  it('visibilitychange to hidden also flushes', () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID } });
    Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
    try {
      document.dispatchEvent(new Event('visibilitychange'));
      expect(names(rig.messages())).toEqual(['page', '$pageleave']);
    } finally {
      Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
    }
  });

  it('carries over the newest 100 and replays them on the next init', async () => {
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, beacon: false });
    rig.respond.fallback = 0; // offline
    for (let i = 0; i < 130; i++) rig.hx.track(`e_${i}`);
    window.dispatchEvent(new Event('pagehide'));
    await vi.advanceTimersByTimeAsync(0);
    const stored = JSON.parse(localStorage.getItem('_hx_q') ?? '[]') as Message[];
    expect(stored).toHaveLength(100);
    expect(stored.at(-1)?.event).toBe('$pageleave');
    const keep = localStorage.getItem('_hx_q') as string;
    rig.dispose();
    const first = rig;
    first.sent.length = 0;
    rig = makeRig({ policy: full, cookies: { _hx_id: ID }, init: false });
    localStorage.setItem('_hx_q', keep);
    rig.hx.init({ key: 'pk_test_example' });
    await rig.hx.flush();
    const ids = rig.messages().map((m) => m.messageId);
    for (const m of stored) expect(ids).toContain(m.messageId);
    expect(localStorage.getItem('_hx_q')).toBeNull();
  });

  it('does not store or replay where device use is not allowed', async () => {
    rig = makeRig({ policy: { mode: 'exempt_measurement', version: 1 }, beacon: false });
    rig.respond.fallback = 0;
    rig.hx.track('a');
    window.dispatchEvent(new Event('pagehide'));
    await vi.advanceTimersByTimeAsync(0);
    expect(localStorage.getItem('_hx_q')).toBeNull();
  });
});
