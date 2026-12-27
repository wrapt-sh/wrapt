import { afterEach, describe, expect, it } from 'vitest';
import { startFakeFlagsServer, type FakeFlagsServer } from './fake-flags.ts';

let srv: FakeFlagsServer | undefined;
afterEach(async () => {
  await srv?.close();
  srv = undefined;
});

const p = (v: string) => ({ format: 1, payload_version: v, features: {} });

describe('fake flags server', () => {
  it('serves the latest object with ETag, cache headers and 304', async () => {
    srv = await startFakeFlagsServer();
    expect(srv.flagsHost).toBe(`${srv.url}/flags/v1`);
    srv.setPayload('ck', p('1'));
    const r = await fetch(`${srv.flagsHost}/ck.json`);
    expect(r.status).toBe(200);
    expect(r.headers.get('cache-control')).toBe(
      'max-age=30, stale-while-revalidate=300, stale-if-error=86400',
    );
    expect(await r.json()).toEqual(p('1'));
    const etag = r.headers.get('etag') ?? '';
    expect(etag).toMatch(/^"[0-9a-f]+"$/);
    const again = await fetch(`${srv.flagsHost}/ck.json`, { headers: { 'If-None-Match': etag } });
    expect(again.status).toBe(304);
    srv.setPayload('ck', p('2'));
    const changed = await fetch(`${srv.flagsHost}/ck.json`, { headers: { 'If-None-Match': etag } });
    expect(changed.status).toBe(200);
    expect(srv.requests.map((q) => q.path)).toEqual([
      '/flags/v1/ck.json',
      '/flags/v1/ck.json',
      '/flags/v1/ck.json',
    ]);
    expect(srv.requests[1]?.headers['if-none-match']).toBe(etag);
  });

  it('keeps every published version as an immutable object', async () => {
    srv = await startFakeFlagsServer();
    srv.setPayload('ck', p('1'));
    srv.setPayload('ck', p('2'));
    const old = await fetch(`${srv.flagsHost}/ck/1.json`);
    expect(await old.json()).toEqual(p('1'));
    expect(old.headers.get('cache-control')).toBe('public, max-age=31536000, immutable');
    expect((await fetch(`${srv.flagsHost}/ck/9.json`)).status).toBe(404);
    expect((await fetch(`${srv.flagsHost}/nope.json`)).status).toBe(404);
  });

  it('plays scripted responses first, then falls back', async () => {
    srv = await startFakeFlagsServer();
    srv.setPayload('ck', p('1'));
    srv.script('/flags/v1/ck.json', [
      { status: 500 },
      { status: 200, body: '{not json' },
      { status: 200, body: { odd: true }, headers: { 'X-Test': 'y' } },
    ]);
    expect((await fetch(`${srv.flagsHost}/ck.json`)).status).toBe(500);
    expect(await (await fetch(`${srv.flagsHost}/ck.json`)).text()).toBe('{not json');
    const third = await fetch(`${srv.flagsHost}/ck.json`);
    expect(third.headers.get('x-test')).toBe('y');
    expect(await third.json()).toEqual({ odd: true });
    expect((await fetch(`${srv.flagsHost}/ck.json`)).status).toBe(200);
  });

  it('delays scripted responses', async () => {
    srv = await startFakeFlagsServer();
    srv.script('/flags/v1/slow.json', [{ status: 200, body: '{}', delayMs: 60 }]);
    const t = Date.now();
    await fetch(`${srv.flagsHost}/slow.json`);
    expect(Date.now() - t).toBeGreaterThanOrEqual(50);
  });

  it('serves the policy as application/jose', async () => {
    srv = await startFakeFlagsServer();
    expect((await fetch(`${srv.url}/_hx/policy`)).status).toBe(404);
    srv.setPolicy('a.b.c');
    const r = await fetch(`${srv.url}/_hx/policy`);
    expect(r.headers.get('content-type')).toBe('application/jose');
    expect(await r.text()).toBe('a.b.c');
    srv.setPolicy(undefined);
    expect((await fetch(`${srv.url}/_hx/policy`)).status).toBe(404);
  });

  it('adds CORS headers only when asked', async () => {
    srv = await startFakeFlagsServer({ cors: true });
    srv.setPayload('ck', p('1'));
    const r = await fetch(`${srv.flagsHost}/ck.json`);
    expect(r.headers.get('access-control-allow-origin')).toBe('*');
    expect(r.headers.get('access-control-expose-headers')).toBe('ETag');
    const pre = await fetch(`${srv.flagsHost}/ck.json`, { method: 'OPTIONS' });
    expect(pre.status).toBe(204);
    await srv.close();
    srv = await startFakeFlagsServer();
    srv.setPayload('ck', p('1'));
    expect(
      (await fetch(`${srv.flagsHost}/ck.json`)).headers.get('access-control-allow-origin'),
    ).toBeNull();
  });

  it('records the requests it receives', async () => {
    srv = await startFakeFlagsServer();
    await fetch(`${srv.flagsHost}/x.json?a=1`, { headers: { 'x-trace': 't' } });
    expect(srv.requests[0]).toMatchObject({ method: 'GET', path: '/flags/v1/x.json?a=1' });
    expect(srv.requests[0]?.headers['x-trace']).toBe('t');
  });
});
