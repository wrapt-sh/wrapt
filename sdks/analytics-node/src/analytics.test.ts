import { EventEmitter } from 'node:events';
import { readFileSync } from 'node:fs';
import { afterEach, describe, expect, it } from 'vitest';
import {
  loadServerVectors,
  matchMessages,
  startFakeReceiver,
  type FakeReceiver,
  type ServerVector,
} from '@wrapt/analytics-conformance';
import { MAX_SERVER_BATCH_BYTES, UUID_RE } from '@wrapt/analytics-core';
import { Analytics, type AnalyticsOptions } from './analytics.ts';
import { LIBRARY_NAME, LIBRARY_VERSION } from './version.ts';

type Msg = Record<string, unknown> & { context: Record<string, unknown> };

const receivers: FakeReceiver[] = [];
const clients: Analytics[] = [];

async function receiver(opts?: Parameters<typeof startFakeReceiver>[0]): Promise<FakeReceiver> {
  const r = await startFakeReceiver(opts);
  receivers.push(r);
  return r;
}

function client(r: { url: string }, extra: Partial<AnalyticsOptions> = {}): Analytics {
  const a = new Analytics({
    writeKey: 'wk_test_example',
    host: r.url,
    flushInterval: 30,
    maxRetries: 3,
    ...extra,
  });
  clients.push(a);
  return a;
}

afterEach(async () => {
  for (const c of clients.splice(0)) await c.shutdown({ timeout: 500 });
  for (const r of receivers.splice(0)) await r.close();
});

function delivered(r: FakeReceiver): Msg[] {
  return r.requests.flatMap((q) => (q.body as { batch: Msg[] }).batch);
}

function play(a: Analytics, v: ServerVector): void {
  for (const call of v.calls) {
    (a[call.method] as (args: unknown) => void)(call.args);
  }
}

describe('conformance vectors (target node)', () => {
  const vectors = loadServerVectors('node');
  it('finds the vectors', () => {
    expect(vectors.length).toBeGreaterThanOrEqual(10);
  });
  for (const v of vectors) {
    it(`${v.name} (${v.file})`, async () => {
      const r = await receiver();
      const { groups, writeKey, ...rest } = v.config;
      const a = client(r, { writeKey, ...rest, ...(groups ? { groups } : {}) });
      play(a, v);
      await a.shutdown({ timeout: 5000 });
      const res = matchMessages(delivered(r), v.expect.messages);
      expect(res.ok ? 'ok' : res.message).toBe('ok');
      expect(a.stats().dropped).toBe(v.expect.dropped ?? 0);
      // the wire body is exactly {batch, sentAt}: no writeKey, no library-internal keys
      for (const q of r.requests) {
        expect(Object.keys(q.body as object).sort()).toEqual(['batch', 'sentAt']);
      }
    });
  }
});

describe('transport', () => {
  it('posts to {host}/v1/batch with Basic auth of the write key', async () => {
    const r = await receiver();
    const a = client(r, { writeKey: 'wk_basic_example' });
    a.track({ userId: 'u1', event: 'e' });
    await a.flush({ timeout: 5000 });
    const q = r.requests[0];
    expect(q?.method).toBe('POST');
    expect(q?.path).toBe('/v1/batch');
    expect(q?.headers.authorization).toBe(
      `Basic ${Buffer.from('wk_basic_example:').toString('base64')}`,
    );
    expect(String(q?.headers['content-type'])).toContain('application/json');
  });

  it('sends a snapshot: mutating properties after track() changes nothing', async () => {
    const r = await receiver();
    const a = client(r);
    const props = { plan: 'pro', nested: { seats: 3 } };
    a.track({ userId: 'u1', event: 'e', properties: props });
    props.plan = 'free';
    props.nested.seats = 99;
    await a.flush({ timeout: 5000 });
    expect(delivered(r)[0]?.properties).toEqual({ plan: 'pro', nested: { seats: 3 } });
  });

  it('keeps a path prefix in the host', async () => {
    const r = await receiver();
    const a = client({ url: `${r.url}/proxy` });
    a.track({ userId: 'u1', event: 'e' });
    await a.flush({ timeout: 5000 });
    expect(r.requests[0]?.path).toBe('/proxy/v1/batch');
  });

  it('requires a host and a write key', () => {
    expect(() => new Analytics({ writeKey: 'k' } as unknown as AnalyticsOptions)).toThrow(/host/);
    expect(
      () => new Analytics({ host: 'http://x.example' } as unknown as AnalyticsOptions),
    ).toThrow(/writeKey/);
    expect(() => new Analytics({ writeKey: 'k', host: '' })).toThrow(/host/);
  });

  it('has the documented defaults', () => {
    const a = new Analytics({ writeKey: 'k', host: 'http://localhost:1' });
    expect(a.config).toEqual({
      flushInterval: 2000,
      flushAt: 100,
      maxQueue: 10_000,
      maxInFlight: 1000,
    });
    void a.shutdown({ timeout: 10 });
  });

  it('sends 100 messages as one batch (flushAt) before the interval fires', async () => {
    const r = await receiver();
    const a = client(r, { flushInterval: 60_000, flushAt: 100 });
    for (let i = 0; i < 100; i++) a.track({ userId: 'u1', event: 'e', properties: { i } });
    await r.waitFor((q) => q.length >= 1, 5000);
    expect(r.requests).toHaveLength(1);
    expect((r.requests[0]?.body as { batch: unknown[] }).batch).toHaveLength(100);
  });

  it('sends a partial batch when the flush interval elapses', async () => {
    const r = await receiver();
    const a = client(r, { flushInterval: 50 });
    a.track({ userId: 'u1', event: 'e1' });
    a.track({ userId: 'u1', event: 'e2' });
    await r.waitFor((q) => q.length >= 1, 5000);
    expect(delivered(r).map((m) => m.event)).toEqual(['e1', 'e2']);
  });

  it('retries 503 then delivers each messageId', async () => {
    const r = await receiver({ responses: [{ status: 503 }, { status: 200 }] });
    const a = client(r);
    a.track({ userId: 'u1', event: 'e1' });
    a.track({ userId: 'u1', event: 'e2' });
    await a.flush({ timeout: 10_000 });
    expect(r.requests.length).toBeGreaterThanOrEqual(2);
    const ids = new Set(delivered(r).map((m) => m.messageId));
    expect(ids.size).toBe(2);
    for (const id of ids) expect(String(id)).toMatch(/^[0-9a-f-]{36}$/);
    // the retried body is the same messages with our ids and shape
    const first = r.requests[0]?.body as { batch: Msg[] };
    const last = r.requests.at(-1)?.body as { batch: Msg[] };
    expect(last.batch.map((m) => m.messageId)).toEqual(first.batch.map((m) => m.messageId));
    expect(a.stats()).toMatchObject({ sent: 2, failed: 0, inFlight: 0 });
  });

  it('waits for Retry-After on 429', async () => {
    const r = await receiver({
      responses: [{ status: 429, headers: { 'Retry-After': '1' } }, { status: 200 }],
    });
    const a = client(r);
    a.track({ userId: 'u1', event: 'e1' });
    await a.flush({ timeout: 10_000 });
    expect(r.requests).toHaveLength(2);
    const gap = (r.requests[1]?.receivedAt ?? 0) - (r.requests[0]?.receivedAt ?? 0);
    expect(gap).toBeGreaterThanOrEqual(950);
    expect(a.stats().sent).toBe(1);
  });

  it('counts a permanently rejected batch (400) as failed, not sent', async () => {
    const r = await receiver({ defaultResponse: { status: 400 } });
    const a = client(r);
    a.track({ userId: 'u1', event: 'e1' });
    await a.flush({ timeout: 5000 });
    expect(r.requests).toHaveLength(1);
    expect(a.stats()).toMatchObject({ sent: 0, failed: 1 });
  });
});

describe('message building', () => {
  it('stamps UUIDv7 id, timestamp, wrapt and library; keeps explicit id and timestamp', async () => {
    const r = await receiver();
    const a = client(r, { release: '1.2.3', environment: 'staging', namespace: 'shop' });
    a.track({ userId: 'u1', event: 'e' });
    a.track({
      userId: 'u1',
      event: 'e',
      messageId: 'my-id-1',
      timestamp: '2026-01-02T03:04:05.678Z',
    });
    await a.shutdown({ timeout: 5000 });
    const [m1, m2] = delivered(r);
    expect(String(m1?.messageId)).toMatch(
      /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/,
    );
    expect(m1?.context.library).toEqual({ name: LIBRARY_NAME, version: LIBRARY_VERSION });
    expect(m1?.context.harness).toEqual({
      source: 'server',
      release: '1.2.3',
      environment: 'staging',
      namespace: 'shop',
    });
    expect(m2?.messageId).toBe('my-id-1');
    expect(m2?.timestamp).toBe('2026-01-02T03:04:05.678Z');
  });

  it('exposes the library version of package.json', () => {
    const pkg = JSON.parse(readFileSync(new URL('../package.json', import.meta.url), 'utf8')) as {
      name: string;
      version: string;
    };
    expect(LIBRARY_NAME).toBe(pkg.name);
    expect(LIBRARY_VERSION).toBe(pkg.version);
  });

  it('passes consent through to context.consent', async () => {
    const r = await receiver();
    const a = client(r);
    a.track({
      userId: 'u1',
      event: 'e',
      consent: { analytics: 'granted', ad_storage: 'denied' },
    });
    await a.shutdown({ timeout: 5000 });
    expect(delivered(r)[0]?.context.consent).toEqual({
      analytics: 'granted',
      ad_storage: 'denied',
    });
  });

  it('throws on invalid input without queueing', () => {
    const a = new Analytics({ writeKey: 'k', host: 'http://localhost:1' });
    expect(() => {
      a.track({ event: 'e' });
    }).toThrow(/userId or anonymousId/);
    expect(() => {
      a.track({ userId: 'u' } as never);
    }).toThrow(/event/);
    expect(a.stats().queued).toBe(0);
    void a.shutdown({ timeout: 10 });
  });

  it('remembers groups per user in a bounded LRU; explicit context.groupId wins', async () => {
    const r = await receiver();
    const a = client(r, { groupMemory: 2 });
    a.group({ userId: 'a', groupId: 'g-a' });
    a.group({ userId: 'b', groupId: 'g-b' });
    a.track({ userId: 'a', event: 'e' }); // a becomes most recent
    a.group({ userId: 'c', groupId: 'g-c' }); // evicts b
    a.track({ userId: 'b', event: 'e' });
    a.track({ userId: 'a', event: 'e', context: { groupId: 'explicit' } });
    a.group({ userId: 'a', groupId: 'g-team', type: 'team' });
    a.track({ userId: 'a', event: 'e' });
    await a.shutdown({ timeout: 5000 });
    const m = delivered(r);
    expect(m[2]?.context.groupId).toBe('g-a');
    expect(m[4]?.context.groupId).toBeUndefined();
    expect(m[4]?.context.groups).toBeUndefined();
    expect(m[5]?.context.groupId).toBe('explicit');
    expect(m[7]?.context).toMatchObject({
      groupId: 'g-a',
      groups: { account: 'g-a', team: 'g-team' },
    });
  });

  it('groupsFor returns a copy of the remembered groups (user first, then anonymous id)', async () => {
    const r = await receiver();
    const a = client(r);
    expect(a.groupsFor({ userId: 'nobody' })).toEqual({});
    expect(a.groupsFor({})).toEqual({});
    a.group({ userId: 'u1', groupId: 'acme' });
    a.group({ userId: 'u1', groupId: 'team-7', type: 'team' });
    a.group({ anonymousId: 'anon-1', groupId: 'globex' });
    const got = a.groupsFor({ userId: 'u1', anonymousId: 'anon-1' });
    expect(got).toEqual({ account: 'acme', team: 'team-7' });
    got.account = 'tampered';
    expect(a.groupsFor({ userId: 'u1' })).toEqual({ account: 'acme', team: 'team-7' });
    expect(a.groupsFor({ anonymousId: 'anon-1' })).toEqual({ account: 'globex' });
    expect(a.groupsFor({ anonymousId: 'anon-2' })).toEqual({});
  });

  it('applies default groups from options', async () => {
    const r = await receiver();
    const a = client(r, { groups: { account: 'acme' } });
    a.track({ userId: 'u1', event: 'e' });
    await a.shutdown({ timeout: 5000 });
    expect(delivered(r)[0]?.context).toMatchObject({
      groupId: 'acme',
      groups: { account: 'acme' },
    });
  });

  it('drops an oversized message and counts it', async () => {
    const r = await receiver();
    const a = client(r);
    a.track({ userId: 'u1', event: 'big', properties: { blob: 'x'.repeat(40_000) } });
    a.track({ userId: 'u1', event: 'ok' });
    await a.shutdown({ timeout: 5000 });
    expect(delivered(r).map((m) => m.event)).toEqual(['ok']);
    expect(a.stats().dropped).toBe(1);
  });

  it('supports alias, page and identify', async () => {
    const r = await receiver();
    const a = client(r);
    a.alias({ userId: 'u2', previousId: 'u1' });
    a.page({ anonymousId: '0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b', name: 'Home' });
    a.identify({ userId: 'u1', traits: { plan: 'pro' } });
    await a.shutdown({ timeout: 5000 });
    expect(delivered(r).map((m) => m.type)).toEqual(['alias', 'page', 'identify']);
  });

  it('uses a UUID-shaped messageId check from core', () => {
    expect(UUID_RE.test('0190a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b')).toBe(true);
  });
});

describe('bounded queue', () => {
  it('drops the oldest beyond maxQueue, never blocks, and counts', async () => {
    const r = await receiver();
    const url = r.url;
    await r.close();
    receivers.splice(receivers.indexOf(r), 1);
    const a = client({ url }, { flushInterval: 60_000, maxRetries: 1 });
    const t0 = Date.now();
    for (let i = 0; i < 12_000; i++) a.track({ userId: 'u1', event: 'e', properties: { i } });
    expect(Date.now() - t0).toBeLessThan(5000);
    // 1,000 handed to the Segment client, 10,000 in the ring, the 1,000 oldest of the rest dropped
    expect(a.stats()).toEqual({
      queued: 10_000,
      inFlight: 1000,
      dropped: 1000,
      sent: 0,
      failed: 0,
    });
    await a.shutdown({ timeout: 200 });
    // the unsent remainder is counted as dropped on shutdown timeout
    expect(a.stats().queued).toBe(0);
    expect(a.stats().dropped).toBeGreaterThanOrEqual(1000);
  }, 30_000);

  it('keeps the newest messages when the ring overflows', async () => {
    const r = await receiver({ defaultResponse: { status: 200, delayMs: 300 } });
    const a = client(r, { maxQueue: 5, flushInterval: 20, flushAt: 1000 });
    // fill the in-flight window (1,000) so later calls sit in the ring
    for (let i = 0; i < 1000; i++) a.track({ userId: 'u1', event: 'warm' });
    for (let i = 0; i < 8; i++) a.track({ userId: 'u1', event: `n${i}` });
    expect(a.stats()).toMatchObject({ queued: 5, dropped: 3 });
    await a.flush({ timeout: 10_000 });
    const names = delivered(r)
      .map((m) => m.event)
      .filter((e) => e !== 'warm');
    expect(names).toEqual(['n3', 'n4', 'n5', 'n6', 'n7']);
    expect(a.stats()).toMatchObject({ queued: 0, inFlight: 0, sent: 1005, dropped: 3 });
  }, 30_000);

  it('drops and counts calls after shutdown', async () => {
    const r = await receiver();
    const a = client(r);
    await a.shutdown({ timeout: 1000 });
    a.track({ userId: 'u1', event: 'late' });
    expect(a.stats().dropped).toBe(1);
    expect(r.requests).toHaveLength(0);
  });
});

describe('batch size', () => {
  it('keeps every request within the batch limit when many large messages are queued', async () => {
    const r = await receiver();
    const a = client(r, { flushAt: 1000, maxRetries: 0 });
    const pad = (n: number): string => 'x'.repeat(n);
    const n = 100;
    for (let i = 0; i < n; i++) {
      a.identify({ userId: `u${i}`, traits: { blob: pad(30_000), i } });
      a.page({ userId: `u${i}`, name: `p${i}`, properties: { blob: pad(30_000), i } });
    }
    // near the per-message limit: Segment's own 32 KB event check must still accept it
    a.identify({ userId: 'edge', traits: { blob: pad(31_500) } });
    await a.flush({ timeout: 20_000 });
    for (const q of r.requests) {
      expect(Buffer.byteLength(q.rawBody)).toBeLessThanOrEqual(MAX_SERVER_BATCH_BYTES);
    }
    const got = delivered(r);
    expect(got).toHaveLength(2 * n + 1);
    const ids = got.filter((m) => m.type === 'identify').map((m) => m.userId);
    expect(new Set(ids).size).toBe(n + 1);
    for (const m of got) {
      const body = (m.type === 'identify' ? m.traits : m.properties) as { blob: string };
      expect(body.blob.length).toBeGreaterThanOrEqual(30_000);
    }
    expect(a.stats().failed).toBe(0);
  }, 30_000);
});

describe('flush and shutdown', () => {
  it('flush delivers everything queued, including more than the in-flight window', async () => {
    const r = await receiver();
    const a = client(r, { flushInterval: 100 });
    for (let i = 0; i < 1234; i++) a.track({ userId: 'u1', event: 'e', properties: { i } });
    await a.flush({ timeout: 15_000 });
    expect(delivered(r)).toHaveLength(1234);
    expect(a.stats()).toMatchObject({ queued: 0, inFlight: 0, sent: 1234 });
  }, 30_000);

  it('shutdown delivers everything and is idempotent', async () => {
    const r = await receiver();
    const a = client(r, { flushInterval: 60_000 });
    for (let i = 0; i < 7; i++) a.track({ userId: 'u1', event: 'e' });
    await Promise.all([a.shutdown({ timeout: 5000 }), a.shutdown({ timeout: 5000 })]);
    expect(delivered(r)).toHaveLength(7);
    await a.shutdown();
  });

  it('flush returns at its timeout when the endpoint hangs', async () => {
    const r = await receiver({ defaultResponse: { status: 200, delayMs: 5000 } });
    const a = client(r);
    a.track({ userId: 'u1', event: 'e' });
    const t0 = Date.now();
    await a.flush({ timeout: 200 });
    expect(Date.now() - t0).toBeLessThan(2000);
  });

  it('disable sends nothing', async () => {
    const r = await receiver();
    const a = client(r, { disable: true });
    a.track({ userId: 'u1', event: 'e' });
    await a.shutdown({ timeout: 2000 });
    expect(r.requests).toHaveLength(0);
  });
});

describe('installShutdownHooks', () => {
  it('shuts down on SIGTERM, SIGINT and beforeExit, and can be uninstalled', async () => {
    for (const sig of ['SIGTERM', 'SIGINT', 'beforeExit']) {
      const r = await receiver();
      const a = client(r, { flushInterval: 60_000 });
      const proc = new EventEmitter();
      const off = a.installShutdownHooks(proc);
      expect(proc.listenerCount('SIGTERM')).toBe(1);
      expect(proc.listenerCount('SIGINT')).toBe(1);
      expect(proc.listenerCount('beforeExit')).toBe(1);
      a.track({ userId: 'u1', event: `via_${sig}` });
      proc.emit(sig);
      await r.waitFor((q) => q.length >= 1, 5000);
      expect(delivered(r).map((m) => m.event)).toEqual([`via_${sig}`]);
      off();
      expect(proc.listenerCount('SIGTERM')).toBe(0);
      expect(proc.listenerCount('beforeExit')).toBe(0);
    }
  });

  it('installs nothing unless asked', () => {
    const proc = new EventEmitter();
    const a = new Analytics({ writeKey: 'k', host: 'http://localhost:1' });
    expect(proc.listenerCount('SIGTERM')).toBe(0);
    void a.shutdown({ timeout: 10 });
  });

  it('re-raises the signal after shutdown when no other listener handles it', async () => {
    const r = await receiver();
    const a = client(r);
    const kills: [number, string][] = [];
    const proc = Object.assign(new EventEmitter(), {
      pid: 4242,
      kill: (pid: number, sig: string) => {
        kills.push([pid, sig]);
        return true;
      },
    });
    a.installShutdownHooks(proc);
    proc.emit('SIGTERM');
    await new Promise((res) => setTimeout(res, 200));
    expect(kills).toEqual([[4242, 'SIGTERM']]);
  });
});
