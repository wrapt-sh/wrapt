import { afterEach, describe, expect, it } from 'vitest';
import { startFakeReceiver, type FakeReceiver } from './fake-receiver.ts';

let rx: FakeReceiver | undefined;
afterEach(async () => {
  await rx?.close();
  rx = undefined;
});

async function post(url: string, body: string, headers: Record<string, string> = {}) {
  return fetch(url, { method: 'POST', body, headers });
}

describe('fake receiver', () => {
  it('records method, path, headers, raw and decoded JSON body', async () => {
    rx = await startFakeReceiver();
    const res = await post(`${rx.url}/v1/batch`, '{"batch":[{"a":1}]}', {
      'content-type': 'application/json',
      authorization: 'Basic abc',
    });
    expect(res.status).toBe(200);
    expect(rx.requests).toHaveLength(1);
    const r = rx.requests[0];
    expect(r?.method).toBe('POST');
    expect(r?.path).toBe('/v1/batch');
    expect(r?.headers.authorization).toBe('Basic abc');
    expect(r?.rawBody).toBe('{"batch":[{"a":1}]}');
    expect(r?.body).toEqual({ batch: [{ a: 1 }] });
  });

  it('decodes text/plain bodies as JSON and keeps undecodable bodies raw', async () => {
    rx = await startFakeReceiver();
    await post(`${rx.url}/e`, '{"writeKey":"k","batch":[]}', { 'content-type': 'text/plain' });
    await post(`${rx.url}/e`, 'not json', { 'content-type': 'text/plain' });
    expect(rx.requests[0]?.body).toEqual({ writeKey: 'k', batch: [] });
    expect(rx.requests[1]?.body).toBeUndefined();
    expect(rx.requests[1]?.rawBody).toBe('not json');
  });

  it('plays scripted responses in order, then the default', async () => {
    rx = await startFakeReceiver({
      responses: [
        { status: 503 },
        { status: 429, headers: { 'retry-after': '1' } },
        { status: 200 },
      ],
    });
    const a = await post(`${rx.url}/x`, '{}');
    const b = await post(`${rx.url}/x`, '{}');
    const c = await post(`${rx.url}/x`, '{}');
    const d = await post(`${rx.url}/x`, '{}');
    expect([a.status, b.status, c.status, d.status]).toEqual([503, 429, 200, 200]);
    expect(b.headers.get('retry-after')).toBe('1');
  });

  it('accepts more responses later and a custom default', async () => {
    rx = await startFakeReceiver({ defaultResponse: { status: 202 } });
    expect((await post(`${rx.url}/x`, '{}')).status).toBe(202);
    rx.respondWith([{ status: 400 }]);
    expect((await post(`${rx.url}/x`, '{}')).status).toBe(400);
    expect((await post(`${rx.url}/x`, '{}')).status).toBe(202);
  });

  it('sets cookies per response', async () => {
    rx = await startFakeReceiver({
      responses: [
        { status: 202, setCookie: ['_hx_id=abc; Path=/; Max-Age=60', '_hx_sid=s; Path=/'] },
      ],
    });
    const res = await post(`${rx.url}/e`, '{}');
    expect(res.headers.getSetCookie()).toEqual([
      '_hx_id=abc; Path=/; Max-Age=60',
      '_hx_sid=s; Path=/',
    ]);
  });

  it('waitFor resolves when the predicate holds and rejects on timeout', async () => {
    rx = await startFakeReceiver();
    const pending = rx.waitFor((reqs) => reqs.length >= 2, 2000);
    void post(`${rx.url}/a`, '{}');
    setTimeout(() => void post(`${rx?.url ?? ''}/b`, '{}'), 20);
    const reqs = await pending;
    expect(reqs.map((r) => r.path)).toEqual(['/a', '/b']);
    await expect(rx.waitFor((r) => r.length > 5, 50)).rejects.toThrow(/timed out/);
  });

  it('close stops the server', async () => {
    rx = await startFakeReceiver();
    const url = rx.url;
    await rx.close();
    rx = undefined;
    await expect(post(`${url}/x`, '{}')).rejects.toThrow();
  });
});
