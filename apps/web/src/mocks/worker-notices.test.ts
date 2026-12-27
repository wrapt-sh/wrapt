import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { runInNewContext } from 'node:vm';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { acknowledgeWorkerNotices, WORKER_NOTICES } from './worker-notices';

/*
 * The committed msw service worker (apps/web/msw/mockServiceWorker.js, equal to the installed msw's)
 * runs in a sandbox that stands in for the worker scope, with one page as its client. A page message
 * opens a message event; the test reports whether the event ends (its `waitUntil` promise settles)
 * or is still open. Chromium stops a worker whose event stays open for 5 minutes, and the restarted
 * worker no longer mocks.
 */

const WORKER_SOURCE = readFileSync(
  join(import.meta.dirname, '..', '..', 'msw', 'mockServiceWorker.js'),
  'utf8',
);

const channels: MessageChannel[] = [];
afterEach(() => {
  for (const channel of channels.splice(0)) {
    channel.port1.close();
    channel.port2.close();
  }
});

/** Records every channel the worker opens, so the test can close its ports afterwards. */
class TrackedChannel extends MessageChannel {
  constructor() {
    super();
    channels.push(this);
  }
}

type Outcome = 'ended' | 'open';

function startWorker() {
  /** The page's `navigator.serviceWorker`: the worker's messages arrive here. */
  const page = new EventTarget();
  const client = {
    id: 'page-1',
    frameType: 'nested',
    postMessage(message: unknown, transfer: unknown[] = []) {
      const event = Object.assign(new Event('message'), {
        data: message,
        ports: transfer.slice(0, 1),
      });
      // A real postMessage delivers on a later task.
      setTimeout(() => page.dispatchEvent(event), 0);
    },
  };
  const listeners = new Map<string, (event: unknown) => void>();
  const scope: Record<string, unknown> = {
    addEventListener: (type: string, listener: (event: unknown) => void) => {
      listeners.set(type, listener);
    },
    clients: {
      get: (id: string) => Promise.resolve(id === client.id ? client : undefined),
      matchAll: () => Promise.resolve([client]),
      claim: () => Promise.resolve(),
    },
    registration: { unregister: () => Promise.resolve(true) },
    skipWaiting: () => Promise.resolve(),
    MessageChannel: TrackedChannel,
    crypto,
    console,
  };
  scope['self'] = scope;
  runInNewContext(WORKER_SOURCE, scope);

  /** Sends a page message to the worker and reports whether its event ends within `wait` ms. */
  async function send(data: string, wait: number): Promise<Outcome> {
    const onMessage = listeners.get('message');
    if (!onMessage) throw new Error('the worker registered no message listener');
    let lifetime: Promise<unknown> | undefined;
    onMessage({
      data,
      source: { id: client.id },
      waitUntil: (promise: Promise<unknown>) => {
        lifetime = promise;
      },
    });
    if (!lifetime) throw new Error(`the worker did not extend the ${data} event`);
    let timer: ReturnType<typeof setTimeout> | undefined;
    const open = new Promise<Outcome>((resolve) => {
      timer = setTimeout(() => {
        resolve('open');
      }, wait);
    });
    try {
      return await Promise.race([lifetime.then((): Outcome => 'ended'), open]);
    } finally {
      clearTimeout(timer);
    }
  }

  return { page, send };
}

const PAGE_MESSAGES = [
  'MOCK_ACTIVATE',
  'KEEPALIVE_REQUEST',
  'INTEGRITY_CHECK_REQUEST',
  'CLIENT_CLOSE',
] as const;

describe('msw service worker notices', () => {
  // Documents the msw defect the page works around; when an msw upgrade fixes it, this fails and
  // acknowledgeWorkerNotices can go.
  it.each(PAGE_MESSAGES)('without a reply from the page, the %s event stays open', async (data) => {
    const worker = startWorker();
    await expect(worker.send(data, 300)).resolves.toBe('open');
  });

  it.each(PAGE_MESSAGES)('with acknowledgeWorkerNotices, the %s event ends', async (data) => {
    const worker = startWorker();
    acknowledgeWorkerNotices(worker.page);
    await expect(worker.send(data, 5000)).resolves.toBe('ended');
  });

  it('acknowledges only the four notices, never a request (msw answers those itself)', () => {
    const page = new EventTarget();
    const remove = acknowledgeWorkerNotices(page);
    const reply = (data: unknown) => {
      const port = { postMessage: vi.fn() };
      page.dispatchEvent(Object.assign(new Event('message'), { data, ports: [port] }));
      return port.postMessage.mock.calls;
    };
    for (const type of WORKER_NOTICES) expect(reply({ type })).toEqual([[null]]);
    expect(reply({ type: 'REQUEST', payload: { id: 'r-1' } })).toEqual([]);
    expect(reply({ type: 'RESPONSE' })).toEqual([]);
    expect(reply({ type: 'REQUEST_ERROR' })).toEqual([]);
    expect(reply('MOCKING_ENABLED')).toEqual([]);
    expect(reply(null)).toEqual([]);
    remove();
    expect(reply({ type: 'MOCKING_ENABLED' })).toEqual([]);
  });
});
