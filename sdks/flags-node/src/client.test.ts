import { afterEach, describe, expect, it } from 'vitest';
import { CLIENT_KEY, payload, rig, rule, until, type Rig } from './test-helpers.ts';
import { Flags } from './flags.ts';
import { LIBRARY_NAME, LIBRARY_VERSION } from './version.ts';

const rigs: Rig[] = [];
async function make(opts?: Parameters<typeof rig>[0]): Promise<Rig> {
  const r = await rig(opts);
  rigs.push(r);
  return r;
}
afterEach(async () => {
  for (const r of rigs.splice(0)) await r.close();
});

const VISITOR = '018f2b6c-0000-7000-8000-000000000004';
const PATH = `/flags/v1/${CLIENT_KEY}.json`;
const fetches = (r: Rig): number => r.server.requests.filter((q) => q.path === PATH).length;

describe('version', () => {
  it('names the library', () => {
    expect([LIBRARY_NAME, LIBRARY_VERSION]).toEqual(['flags-node', '0.0.0']);
  });
});

describe('delivery', () => {
  it('fetches the latest object at construction; ready() resolves after it', async () => {
    const r = await make();
    const f = r.flags();
    await f.ready();
    expect(r.server.requests[0]?.path).toBe(PATH);
    expect(f.evaluator({ anonymousId: VISITOR }).getVariant('AB-1')).toBe('B');
  });

  it('returns the caller defaults before any payload and keeps them when the first fetch fails', async () => {
    const r = await make({ publish: false });
    const f = r.flags();
    const ev = f.evaluator({ anonymousId: VISITOR });
    expect(ev.isOn('new-checkout')).toBe(false);
    expect(ev.getValue('new-checkout', 'fallback')).toBe('fallback');
    expect(ev.getVariant('AB-1')).toBeUndefined();
    await f.ready(); // 404
    expect(f.stats().fetchErrors).toBe(1);
    expect(ev.getValue('new-checkout', 'fallback')).toBe('fallback');
  });

  it('ready() resolves (never rejects) when the server is unreachable', async () => {
    const r = await make();
    const f = r.flags({ flagsHost: 'http://127.0.0.1:1/flags/v1' });
    await expect(f.ready()).resolves.toBeUndefined();
    expect(f.stats().fetchErrors).toBe(1);
  });

  it('polls with If-None-Match and keeps the payload on 304', async () => {
    const r = await make();
    const f = r.flags({ pollIntervalMs: 40 });
    await f.ready();
    await until(() => fetches(r) >= 3);
    const polls = r.server.requests.filter((q) => q.path === PATH);
    expect(polls[0]?.headers['if-none-match']).toBeUndefined();
    expect(polls[1]?.headers['if-none-match']).toMatch(/^"[0-9a-f]+"$/);
    expect(f.evaluator({ anonymousId: VISITOR }).getVariant('AB-1')).toBe('B');
    expect(f.stats().fetchErrors).toBe(0);
  });

  it('keeps the last good payload on 500, a timeout, malformed JSON and an unknown format', async () => {
    const r = await make();
    const f = r.flags({ pollIntervalMs: 0, fetchTimeoutMs: 60 });
    await f.ready();
    const ev = f.evaluator({ anonymousId: VISITOR });
    r.server.script(PATH, [
      { status: 500 },
      { status: 200, body: '{}', delayMs: 300 },
      { status: 200, body: '{not json' },
      { status: 200, body: { format: 2, features: {} } },
    ]);
    for (let i = 0; i < 4; i++) await f.refresh();
    expect(ev.getVariant('AB-1')).toBe('B');
    const s = f.stats();
    expect(s.fetchErrors).toBe(2); // 500 and the timeout
    expect(s.payloadErrors).toBe(2); // malformed JSON and the unknown format
  });

  it('picks up a kill-switch force rule on the next poll', async () => {
    const r = await make();
    const f = r.flags({ pollIntervalMs: 30 });
    await f.ready();
    const ev = f.evaluator({ anonymousId: VISITOR });
    expect(ev.isOn('new-checkout')).toBe(true);
    r.server.setPayload(
      CLIENT_KEY,
      payload({
        version: '18',
        rules: [{ force: false }, rule()],
      }),
    );
    // an evaluator is a per-request snapshot of the payload; the next one sees the kill switch
    await until(() => !f.evaluator({ anonymousId: VISITOR }).isOn('new-checkout'));
    expect(f.evaluator({ anonymousId: VISITOR }).getVariant('AB-1')).toBeUndefined();
  });

  it('close() stops polling and the timer does not hold the process', async () => {
    const r = await make();
    const f = r.flags({ pollIntervalMs: 20 });
    await f.ready();
    await until(() => fetches(r) >= 2);
    f.close();
    await new Promise((x) => setTimeout(x, 30));
    const n = fetches(r);
    await new Promise((x) => setTimeout(x, 120));
    expect(fetches(r)).toBe(n);
    f.close(); // idempotent
  });

  it('unrefs the poll timer', async () => {
    const r = await make();
    const real = globalThis.setInterval;
    let unrefs = 0;
    globalThis.setInterval = (...a: Parameters<typeof setInterval>) => {
      const t = real(...a);
      const u = t.unref.bind(t);
      t.unref = () => {
        unrefs++;
        return u();
      };
      return t;
    };
    try {
      const f = r.flags({ pollIntervalMs: 1000 });
      await f.ready();
      f.close();
    } finally {
      globalThis.setInterval = real;
    }
    expect(unrefs).toBe(1);
  });

  it('counts invalid rules at load in stats()', async () => {
    const r = await make({ publish: false });
    r.server.setPayload(CLIENT_KEY, payload({ rules: [rule({ hashVersion: 1 })] }));
    const f = r.flags();
    await f.ready();
    expect(f.stats()).toMatchObject({ invalidRules: 1, payloadErrors: 0, fetchErrors: 0 });
  });

  it('exposes every counter in stats()', async () => {
    const r = await make();
    const f: Flags = r.flags();
    expect(Object.keys(f.stats()).sort()).toEqual(
      [
        'deduped',
        'exposureNoIdentity',
        'exposures',
        'fetchErrors',
        'handoffMismatch',
        'invalidRules',
        'invalidUnitId',
        'missingHashAttribute',
        'payloadErrors',
        'policyErrors',
      ].sort(),
    );
  });
});
