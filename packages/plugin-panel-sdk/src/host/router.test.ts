import { describe, expect, it, vi } from 'vitest';

import { REQUEST_TYPES } from '../protocol.ts';
import { createFakePortPair, flush } from '../testing.ts';
import { HostError, createHostRouter, type HostHandler } from './router.ts';

const NONCE = 'nonce-1';

function setup(handlers: Record<string, HostHandler> = {}, onClose?: () => void) {
  const [hostPort, panelPort] = createFakePortPair();
  const router = createHostRouter({
    port: hostPort,
    nonce: NONCE,
    handlers,
    ...(onClose === undefined ? {} : { onClose }),
  });
  return { hostPort, panelPort, router };
}

function request(type: string, id = 'r1', payload?: unknown): Record<string, unknown> {
  return { v: 1, id, type, nonce: NONCE, ...(payload === undefined ? {} : { payload }) };
}

describe('createHostRouter', () => {
  it('dispatches a request and answers with the same id', async () => {
    const handler = vi.fn(() => Promise.resolve('dark'));
    const { hostPort, panelPort } = setup({ 'theme.get': handler });
    panelPort.postMessage(request('theme.get', 'abc'));
    await flush();
    expect(handler).toHaveBeenCalledTimes(1);
    expect(hostPort.sent).toEqual([
      { v: 1, id: 'abc', type: 'response', nonce: NONCE, ok: true, payload: 'dark' },
    ]);
  });

  it('routes the ready acknowledgement, which is in the allow-list and takes no payload', async () => {
    const handler = vi.fn<(payload: unknown) => Promise<unknown>>(() => Promise.resolve(null));
    const { hostPort, panelPort } = setup({ ready: handler });
    expect(REQUEST_TYPES).toContain('ready');
    panelPort.postMessage(request('ready', 'ready'));
    await flush();
    expect(handler).toHaveBeenCalledWith(undefined);
    expect(hostPort.sent).toEqual([
      { v: 1, id: 'ready', type: 'response', nonce: NONCE, ok: true, payload: null },
    ]);
  });

  it('passes the payload to the handler', async () => {
    const handler = vi.fn<(payload: unknown) => Promise<unknown>>(() => Promise.resolve(null));
    const { panelPort } = setup({ resize: handler });
    panelPort.postMessage(request('resize', 'r1', { height: 120 }));
    await flush();
    expect(handler).toHaveBeenCalledWith({ height: 120 });
  });

  it('ignores messages that are not objects', async () => {
    const handler = vi.fn(() => Promise.resolve(1));
    const { hostPort, panelPort } = setup({ 'theme.get': handler });
    panelPort.postMessage('hello');
    panelPort.postMessage(null);
    panelPort.postMessage(42);
    panelPort.postMessage([request('theme.get')]);
    await flush();
    expect(handler).not.toHaveBeenCalled();
    expect(hostPort.sent).toEqual([]);
  });

  it('answers bad_message to a wrong protocol version', async () => {
    const handler = vi.fn(() => Promise.resolve(1));
    const { hostPort, panelPort } = setup({ 'theme.get': handler });
    panelPort.postMessage({ ...request('theme.get'), v: 2 });
    await flush();
    expect(handler).not.toHaveBeenCalled();
    expect(hostPort.sent).toEqual([
      {
        v: 1,
        id: 'r1',
        type: 'response',
        nonce: NONCE,
        ok: false,
        error: { code: 'bad_message', message: 'Unsupported protocol version.' },
      },
    ]);
  });

  it('ignores a message without a string id', async () => {
    const handler = vi.fn(() => Promise.resolve(1));
    const { hostPort, panelPort } = setup({ 'theme.get': handler });
    panelPort.postMessage({ v: 1, type: 'theme.get', nonce: NONCE });
    panelPort.postMessage({ v: 1, id: 7, type: 'theme.get', nonce: NONCE });
    await flush();
    expect(handler).not.toHaveBeenCalled();
    expect(hostPort.sent).toEqual([]);
  });

  it('ignores a wrong or missing nonce without answering', async () => {
    const handler = vi.fn(() => Promise.resolve(1));
    const { hostPort, panelPort } = setup({ 'theme.get': handler });
    panelPort.postMessage({ ...request('theme.get'), nonce: 'other' });
    panelPort.postMessage({ v: 1, id: 'r2', type: 'theme.get' });
    await flush();
    expect(handler).not.toHaveBeenCalled();
    expect(hostPort.sent).toEqual([]);
  });

  it('answers unknown_type to a type outside the allow-list', async () => {
    const handler = vi.fn(() => Promise.resolve(1));
    const { hostPort, panelPort } = setup({ 'theme.get': handler, fetch: handler });
    panelPort.postMessage(request('fetch'));
    panelPort.postMessage(request('__proto__', 'r2'));
    panelPort.postMessage(request('response', 'r3'));
    await flush();
    expect(handler).not.toHaveBeenCalled();
    expect(hostPort.sent).toHaveLength(3);
    for (const message of hostPort.sent) {
      expect(message).toMatchObject({ ok: false, error: { code: 'unknown_type' } });
    }
  });

  it('answers unknown_type to an allowed type that has no handler', async () => {
    const { hostPort, panelPort } = setup({});
    panelPort.postMessage(request('data.list'));
    await flush();
    expect(hostPort.sent[0]).toMatchObject({ ok: false, error: { code: 'unknown_type' } });
  });

  it('answers too_large above 64 KiB and does not call the handler', async () => {
    const handler = vi.fn<(payload: unknown) => Promise<unknown>>(() => Promise.resolve(null));
    const { hostPort, panelPort } = setup({ 'data.put': handler });
    panelPort.postMessage(
      request('data.put', 'big', { collection: 'c', key: 'k', doc: 'x'.repeat(70 * 1024) }),
    );
    await flush();
    expect(handler).not.toHaveBeenCalled();
    expect(hostPort.sent[0]).toMatchObject({
      id: 'big',
      ok: false,
      error: { code: 'too_large' },
    });
  });

  it('accepts a message just under the limit', async () => {
    const handler = vi.fn<(payload: unknown) => Promise<unknown>>(() => Promise.resolve(null));
    const { panelPort } = setup({ 'data.put': handler });
    panelPort.postMessage(
      request('data.put', 'ok', { collection: 'c', key: 'k', doc: 'x'.repeat(60 * 1024) }),
    );
    await flush();
    expect(handler).toHaveBeenCalledTimes(1);
  });

  it('answers bad_message when the size cannot be computed', async () => {
    const handler = vi.fn<(payload: unknown) => Promise<unknown>>(() => Promise.resolve(null));
    const { hostPort, panelPort } = setup({ 'data.put': handler });
    const cyclic: Record<string, unknown> = {};
    cyclic['self'] = cyclic;
    panelPort.postMessage(request('data.put', 'cyc', cyclic));
    await flush();
    expect(handler).not.toHaveBeenCalled();
    expect(hostPort.sent[0]).toMatchObject({
      id: 'cyc',
      ok: false,
      error: { code: 'bad_message' },
    });
  });

  it('maps a HostError to its code and message', async () => {
    const { hostPort, panelPort } = setup({
      navigate: () => Promise.reject(new HostError('forbidden_path', 'Not a Wrapt path.')),
    });
    panelPort.postMessage(request('navigate', 'n1', { path: 'https://x' }));
    await flush();
    expect(hostPort.sent[0]).toEqual({
      v: 1,
      id: 'n1',
      type: 'response',
      nonce: NONCE,
      ok: false,
      error: { code: 'forbidden_path', message: 'Not a Wrapt path.' },
    });
  });

  it('maps other exceptions to a generic unavailable without the raw text', async () => {
    const { hostPort, panelPort } = setup({
      'theme.get': () => Promise.reject(new Error('secret db password leaked')),
      'project.get': () => {
        throw new TypeError('secret sync failure');
      },
    });
    panelPort.postMessage(request('theme.get', 'a'));
    panelPort.postMessage(request('project.get', 'b'));
    await flush();
    expect(hostPort.sent).toHaveLength(2);
    for (const message of hostPort.sent) {
      expect(message).toMatchObject({ ok: false, error: { code: 'unavailable' } });
      expect(JSON.stringify(message)).not.toContain('secret');
    }
  });

  it('answers unavailable when the result cannot be posted', async () => {
    const { hostPort, panelPort } = setup({ 'theme.get': () => Promise.resolve('dark') });
    hostPort.failNextPost = true;
    panelPort.postMessage(request('theme.get', 'a'));
    await flush();
    expect(hostPort.sent[0]).toMatchObject({ id: 'a', ok: false, error: { code: 'unavailable' } });
  });

  it('pushes the theme as an event', () => {
    const { hostPort, router } = setup();
    router.push('theme', 'dark');
    router.push('theme', 'light');
    expect(hostPort.sent).toEqual([
      { v: 1, id: 'e1', type: 'event', nonce: NONCE, name: 'theme', payload: 'dark' },
      { v: 1, id: 'e2', type: 'event', nonce: NONCE, name: 'theme', payload: 'light' },
    ]);
  });

  it('closes the port, calls onClose once and ignores later messages', async () => {
    const onClose = vi.fn();
    const handler = vi.fn(() => Promise.resolve(1));
    const { hostPort, panelPort, router } = setup({ 'theme.get': handler }, onClose);
    router.close();
    router.close();
    expect(hostPort.closed).toBe(true);
    expect(hostPort.listenerCount).toBe(0);
    expect(onClose).toHaveBeenCalledTimes(1);
    panelPort.postMessage(request('theme.get'));
    await flush();
    expect(handler).not.toHaveBeenCalled();
    router.push('theme', 'dark');
    expect(hostPort.sent).toEqual([]);
  });

  it('does not answer a request whose handler finishes after close', async () => {
    let finish: (value: unknown) => void = () => {};
    const { hostPort, panelPort, router } = setup({
      'theme.get': () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    panelPort.postMessage(request('theme.get'));
    await flush();
    router.close();
    finish('dark');
    await flush();
    expect(hostPort.sent).toEqual([]);
  });
});
