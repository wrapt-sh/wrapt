import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import { PanelError, connect, type PanelClient } from './panel.ts';
import { createHostRouter, HostError } from './host/index.ts';
import { FakePort, FakeWindow, createFakePortPair } from './testing.ts';

const NONCE = 'nonce-1';

function hello(overrides: Record<string, unknown> = {}): Record<string, unknown> {
  return { type: 'wrapt.hello', v: 1, nonce: NONCE, ...overrides };
}

function deliverHello(
  win: FakeWindow,
  port: FakePort,
  overrides: Record<string, unknown> = {},
  source: unknown = win.parent,
): void {
  win.dispatch({ data: hello(overrides), source, ports: [port] });
}

function lastSent(port: FakePort): Record<string, unknown> {
  return port.sent[port.sent.length - 1] as Record<string, unknown>;
}

/** What the panel sent apart from the automatic `ready` acknowledgement. */
function requestsOf(port: FakePort): Record<string, unknown>[] {
  return (port.sent as Record<string, unknown>[]).filter((m) => m['type'] !== 'ready');
}

describe('connect', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('resolves with a client when the parent says hello', async () => {
    const win = new FakeWindow();
    const [hostPort, panelPort] = createFakePortPair();
    const promise = connect({ target: win });
    deliverHello(win, panelPort);
    const client = await promise;
    expect(typeof client.theme).toBe('function');
    expect(win.listenerCount).toBe(0);
    expect(hostPort.closed).toBe(false);
    client.close();
  });

  it('sends one ready request on the port right after the hello, and never rejects on it', async () => {
    const win = new FakeWindow();
    const [, panelPort] = createFakePortPair();
    const promise = connect({ target: win });
    expect(panelPort.sent).toEqual([]);
    deliverHello(win, panelPort);
    const client = await promise;
    expect(panelPort.sent).toEqual([{ v: 1, id: 'ready', type: 'ready', nonce: NONCE }]);
    // Nobody answers it: the client still works and no timer is left to reject it.
    await vi.advanceTimersByTimeAsync(20_000);
    expect(panelPort.sent).toHaveLength(1);
    client.close();
  });

  it('still connects when the ready request cannot be posted', async () => {
    const win = new FakeWindow();
    const [, panelPort] = createFakePortPair();
    panelPort.failNextPost = true;
    const promise = connect({ target: win });
    deliverHello(win, panelPort);
    const client = await promise;
    expect(typeof client.theme).toBe('function');
    client.close();
  });

  it('ignores a hello from a source other than the parent', async () => {
    const win = new FakeWindow();
    const [, panelPort] = createFakePortPair();
    const promise = connect({ target: win, timeoutMs: 1000 });
    const assertion = expect(promise).rejects.toMatchObject({ code: 'timeout' });
    deliverHello(win, panelPort, {}, {});
    deliverHello(win, panelPort, {}, null);
    await vi.advanceTimersByTimeAsync(1000);
    await assertion;
  });

  it('ignores malformed hellos and a hello without a port', async () => {
    const win = new FakeWindow();
    const [, panelPort] = createFakePortPair();
    const promise = connect({ target: win, timeoutMs: 1000 });
    const assertion = expect(promise).rejects.toMatchObject({ code: 'timeout' });
    deliverHello(win, panelPort, { type: 'other' });
    deliverHello(win, panelPort, { v: 2 });
    deliverHello(win, panelPort, { nonce: '' });
    deliverHello(win, panelPort, { nonce: 7 });
    win.dispatch({ data: hello(), source: win.parent, ports: [] });
    win.dispatch({ data: hello(), source: win.parent, ports: ['not a port'] });
    win.dispatch({ data: 'wrapt.hello', source: win.parent, ports: [panelPort] });
    await vi.advanceTimersByTimeAsync(1000);
    await assertion;
  });

  it('accepts only the first hello', async () => {
    const win = new FakeWindow();
    const [, panelA] = createFakePortPair();
    const [hostB, panelB] = createFakePortPair();
    const promise = connect({ target: win });
    deliverHello(win, panelA);
    deliverHello(win, panelB, { nonce: 'second' });
    const client = await promise;
    const pending = client.theme();
    expect(win.listenerCount).toBe(0);
    expect(lastSent(panelA)).toMatchObject({ nonce: NONCE, type: 'theme.get' });
    expect(panelB.sent).toEqual([]);
    expect(hostB.sent).toEqual([]);
    client.close();
    await expect(pending).rejects.toBeInstanceOf(PanelError);
  });

  it('returns the same promise when called again on the same window', () => {
    const win = new FakeWindow();
    const first = connect({ target: win, timeoutMs: 1000 });
    const second = connect({ target: win });
    expect(second).toBe(first);
    first.catch(() => {});
  });

  it('rejects with a timeout error when no hello arrives and removes its listener', async () => {
    const win = new FakeWindow();
    const promise = connect({ target: win, timeoutMs: 500 });
    const assertion = expect(promise).rejects.toMatchObject({
      name: 'PanelError',
      code: 'timeout',
    });
    await vi.advanceTimersByTimeAsync(500);
    await assertion;
    expect(win.listenerCount).toBe(0);
  });

  it('can connect again after a timeout', async () => {
    const win = new FakeWindow();
    const first = connect({ target: win, timeoutMs: 500 });
    const assertion = expect(first).rejects.toMatchObject({ code: 'timeout' });
    await vi.advanceTimersByTimeAsync(500);
    await assertion;
    const [, panelPort] = createFakePortPair();
    const second = connect({ target: win });
    deliverHello(win, panelPort);
    const client = await second;
    client.close();
  });
});

describe('PanelClient', () => {
  async function connected(timeoutMs?: number): Promise<{
    client: PanelClient;
    hostPort: FakePort;
    panelPort: FakePort;
  }> {
    const win = new FakeWindow();
    const [hostPort, panelPort] = createFakePortPair();
    const promise = connect({ target: win, ...(timeoutMs === undefined ? {} : { timeoutMs }) });
    deliverHello(win, panelPort);
    return { client: await promise, hostPort, panelPort };
  }

  function respond(hostPort: FakePort, id: unknown, extra: Record<string, unknown>): void {
    hostPort.postMessage({ v: 1, id, type: 'response', nonce: NONCE, ...extra });
  }

  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('sends an enveloped request with the nonce and resolves on the matching response', async () => {
    const { client, hostPort, panelPort } = await connected();
    const pending = client.theme();
    const sent = lastSent(panelPort);
    expect(sent).toEqual({ v: 1, id: sent['id'], type: 'theme.get', nonce: NONCE });
    respond(hostPort, sent['id'], { ok: true, payload: 'dark' });
    await expect(pending).resolves.toBe('dark');
    client.close();
  });

  it('correlates concurrent requests by id, in any order', async () => {
    const { client, hostPort, panelPort } = await connected();
    const first = client.data.get('notes', 'a');
    const second = client.data.get('notes', 'b');
    const [one, two] = requestsOf(panelPort);
    expect(one?.['id']).not.toBe(two?.['id']);
    respond(hostPort, two?.['id'], { ok: true, payload: 'B' });
    respond(hostPort, one?.['id'], { ok: true, payload: 'A' });
    await expect(first).resolves.toBe('A');
    await expect(second).resolves.toBe('B');
    client.close();
  });

  it('builds the typed payloads', async () => {
    const { client, panelPort } = await connected();
    const calls = [
      client.project(),
      client.resize(240),
      client.navigate('/tasks/T-1'),
      client.data.get('c', 'k'),
      client.data.put('c', 'k', { a: 1 }),
      client.data.put('c', 'k', { a: 1 }, { ifMatch: 'v1' }),
      client.data.delete('c', 'k'),
      client.data.delete('c', 'k', { ifMatch: 'v2' }),
      client.data.list('c'),
      client.data.list('c', { cursor: 'x', limit: 10 }),
    ];
    for (const call of calls) {
      call.catch(() => {});
    }
    const pick = (message: unknown): unknown => {
      const { type, payload } = message as Record<string, unknown>;
      return [type, payload];
    };
    expect(requestsOf(panelPort).map(pick)).toEqual([
      ['project.get', undefined],
      ['resize', { height: 240 }],
      ['navigate', { path: '/tasks/T-1' }],
      ['data.get', { collection: 'c', key: 'k' }],
      ['data.put', { collection: 'c', key: 'k', doc: { a: 1 } }],
      ['data.put', { collection: 'c', key: 'k', doc: { a: 1 }, ifMatch: 'v1' }],
      ['data.delete', { collection: 'c', key: 'k' }],
      ['data.delete', { collection: 'c', key: 'k', ifMatch: 'v2' }],
      ['data.list', { collection: 'c' }],
      ['data.list', { collection: 'c', cursor: 'x', limit: 10 }],
    ]);
    client.close();
    await Promise.allSettled(calls);
  });

  it('rejects with PanelError carrying the host code and message', async () => {
    const { client, hostPort, panelPort } = await connected();
    const pending = client.data.get('c', 'k');
    respond(hostPort, lastSent(panelPort)['id'], {
      ok: false,
      error: { code: 'not_found', message: 'No such document.' },
    });
    await expect(pending).rejects.toMatchObject({
      name: 'PanelError',
      code: 'not_found',
      message: 'No such document.',
    });
    client.close();
  });

  it('rejects with bad_message on a malformed error', async () => {
    const { client, hostPort, panelPort } = await connected();
    const pending = client.data.get('c', 'k');
    respond(hostPort, lastSent(panelPort)['id'], { ok: false, error: { code: 'nope' } });
    await expect(pending).rejects.toMatchObject({ code: 'bad_message' });
    client.close();
  });

  it('drops a response with the wrong nonce, then times out', async () => {
    const { client, hostPort, panelPort } = await connected(1000);
    const pending = client.theme();
    const assertion = expect(pending).rejects.toMatchObject({ code: 'timeout' });
    hostPort.postMessage({
      v: 1,
      id: lastSent(panelPort)['id'],
      type: 'response',
      nonce: 'forged',
      ok: true,
      payload: 'dark',
    });
    await vi.advanceTimersByTimeAsync(1000);
    await assertion;
    client.close();
  });

  it('drops responses with an unknown id, a wrong version or no type', async () => {
    const { client, hostPort, panelPort } = await connected(1000);
    const pending = client.theme();
    const assertion = expect(pending).rejects.toMatchObject({ code: 'timeout' });
    respond(hostPort, 'unknown', { ok: true, payload: 'dark' });
    respond(hostPort, lastSent(panelPort)['id'], { v: 2, ok: true, payload: 'dark' });
    hostPort.postMessage({ v: 1, id: lastSent(panelPort)['id'], nonce: NONCE, ok: true });
    hostPort.postMessage('junk');
    await vi.advanceTimersByTimeAsync(1000);
    await assertion;
    client.close();
  });

  it('rejects a request with a timeout error after the default 10 s', async () => {
    const { client } = await connected();
    const pending = client.resize(100);
    const assertion = expect(pending).rejects.toMatchObject({ code: 'timeout' });
    await vi.advanceTimersByTimeAsync(9999);
    await vi.advanceTimersByTimeAsync(1);
    await assertion;
    client.close();
  });

  it('ignores a response that arrives after its timeout', async () => {
    const { client, hostPort, panelPort } = await connected(100);
    const pending = client.theme();
    const id = lastSent(panelPort)['id'];
    const assertion = expect(pending).rejects.toMatchObject({ code: 'timeout' });
    await vi.advanceTimersByTimeAsync(100);
    await assertion;
    respond(hostPort, id, { ok: true, payload: 'dark' });
    await vi.advanceTimersByTimeAsync(0);
    client.close();
  });

  it('falls back to light for a bad theme and to null for a bad project', async () => {
    const { client, hostPort, panelPort } = await connected();
    const theme = client.theme();
    respond(hostPort, lastSent(panelPort)['id'], { ok: true, payload: 'neon' });
    await expect(theme).resolves.toBe('light');
    const project = client.project();
    respond(hostPort, lastSent(panelPort)['id'], { ok: true, payload: { id: 1 } });
    await expect(project).resolves.toBeNull();
    const real = client.project();
    respond(hostPort, lastSent(panelPort)['id'], {
      ok: true,
      payload: { id: 'p1', slug: 'acme', name: 'Acme', extra: true },
    });
    await expect(real).resolves.toEqual({ id: 'p1', slug: 'acme', name: 'Acme' });
    client.close();
  });

  it('delivers pushed themes to subscribers until they unsubscribe', async () => {
    const { client, hostPort } = await connected();
    const seen: string[] = [];
    const unsubscribe = client.onTheme((theme) => {
      seen.push(theme);
    });
    const push = (nonce: string, payload: unknown): void => {
      hostPort.postMessage({ v: 1, id: 'e', type: 'event', nonce, name: 'theme', payload });
    };
    push(NONCE, 'dark');
    push('forged', 'light');
    push(NONCE, 'neon');
    await vi.advanceTimersByTimeAsync(0);
    expect(seen).toEqual(['dark']);
    unsubscribe();
    push(NONCE, 'light');
    await vi.advanceTimersByTimeAsync(0);
    expect(seen).toEqual(['dark']);
    client.close();
  });

  it('rejects pending and later requests after close and closes the port', async () => {
    const { client, panelPort } = await connected();
    const pending = client.theme();
    client.close();
    client.close();
    expect(panelPort.closed).toBe(true);
    await expect(pending).rejects.toMatchObject({ code: 'unavailable' });
    await expect(client.theme()).rejects.toMatchObject({ code: 'unavailable' });
  });

  it('rejects with unavailable when the port cannot post', async () => {
    const { client, panelPort } = await connected();
    panelPort.failNextPost = true;
    await expect(client.data.put('c', 'k', { a: 1 })).rejects.toMatchObject({
      code: 'unavailable',
    });
    client.close();
  });
});

describe('panel and host together', () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('round-trips requests, errors and pushes', async () => {
    const win = new FakeWindow();
    const [hostPort, panelPort] = createFakePortPair();
    const router = createHostRouter({
      port: hostPort,
      nonce: NONCE,
      handlers: {
        'theme.get': () => Promise.resolve('dark'),
        'data.get': () => Promise.reject(new HostError('not_found', 'No such document.')),
      },
    });
    const promise = connect({ target: win });
    deliverHello(win, panelPort);
    const client = await promise;

    const theme = client.theme();
    await vi.advanceTimersByTimeAsync(10);
    await expect(theme).resolves.toBe('dark');

    const doc = client.data.get('c', 'k');
    const docAssertion = expect(doc).rejects.toMatchObject({ code: 'not_found' });
    await vi.advanceTimersByTimeAsync(10);
    await docAssertion;

    const seen: string[] = [];
    client.onTheme((value) => {
      seen.push(value);
    });
    router.push('theme', 'light');
    await vi.advanceTimersByTimeAsync(10);
    expect(seen).toEqual(['light']);

    router.close();
    client.close();
  });
});
