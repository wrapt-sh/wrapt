import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import vm from 'node:vm';
import { describe, expect, it } from 'vitest';
import { fillWorker } from '../vite-pwa.ts';

const ORIGIN = 'https://app.example';
const source = readFileSync(join(import.meta.dirname, '..', 'pwa', 'sw.js'), 'utf8');

interface FakeResponse {
  status: number;
  type: string;
  body: string;
  clone: () => FakeResponse;
}

function response(body: string, init: { status?: number; type?: string } = {}): FakeResponse {
  const self: FakeResponse = {
    status: init.status ?? 200,
    type: init.type ?? 'basic',
    body,
    clone: () => self,
  };
  return self;
}

type Store = Map<string, Map<string, FakeResponse>>;

function fakeCaches(store: Store) {
  const open = (name: string) => {
    let entries = store.get(name);
    if (!entries) {
      entries = new Map();
      store.set(name, entries);
    }
    const map = entries;
    return Promise.resolve({
      put: (key: string, value: FakeResponse) => {
        map.set(key, value);
        return Promise.resolve();
      },
      match: (key: string) => Promise.resolve(map.get(key)),
    });
  };
  return {
    open,
    keys: () => Promise.resolve([...store.keys()]),
    delete: (name: string) => Promise.resolve(store.delete(name)),
  };
}

interface Network {
  /** Path (with query) to response; a missing path rejects like an offline network. */
  routes: Map<string, FakeResponse>;
  online: boolean;
  calls: string[];
  /** The init argument of each fetch call, by path (undefined when the call had none). */
  inits: { path: string; init: Record<string, unknown> | undefined }[];
}

function network(routes: Record<string, FakeResponse | string>): Network {
  return {
    online: true,
    calls: [],
    inits: [],
    routes: new Map(
      Object.entries(routes).map(([path, value]) => [
        path,
        typeof value === 'string' ? response(value) : value,
      ]),
    ),
  };
}

interface RequestOptions {
  method?: string;
  mode?: string;
  headers?: Record<string, string>;
}

function request(path: string, init: RequestOptions = {}) {
  const headers = new Map(Object.entries(init.headers ?? {}).map(([k, v]) => [k.toLowerCase(), v]));
  return {
    url: path.startsWith('http') ? path : `${ORIGIN}${path}`,
    method: init.method ?? 'GET',
    mode: init.mode ?? 'cors',
    headers: { has: (name: string) => headers.has(name.toLowerCase()) },
  };
}

type Listener = (event: unknown) => void;

interface FakeWindow {
  url: string;
  navigated: string[];
  focused: number;
  navigate: (url: string) => Promise<FakeWindow>;
  focus: () => Promise<FakeWindow>;
}

function fakeWindow(url: string): FakeWindow {
  const w: FakeWindow = {
    url,
    navigated: [],
    focused: 0,
    navigate: (to) => {
      w.navigated.push(to);
      return Promise.resolve(w);
    },
    focus: () => {
      w.focused += 1;
      return Promise.resolve(w);
    },
  };
  return w;
}

function loadWorker(options: { list: string[]; version: string; net: Network; store: Store }) {
  const { net } = options;
  const pushed = {
    shown: [] as Record<string, unknown>[],
    opened: [] as string[],
    windows: [] as FakeWindow[],
  };
  const listeners = new Map<string, Listener>();
  const sandbox = {
    self: {
      location: { origin: ORIGIN },
      addEventListener: (type: string, listener: Listener) => listeners.set(type, listener),
    },
    caches: fakeCaches(options.store),
    fetch: (input: string | { url: string }, init?: Record<string, unknown>) => {
      const url = typeof input === 'string' ? input : input.url;
      const path = url.replace(ORIGIN, '');
      net.calls.push(path);
      net.inits.push({ path, init });
      const found = net.routes.get(path);
      return net.online && found
        ? Promise.resolve(found)
        : Promise.reject(new TypeError('network error'));
    },
    URL,
    Promise,
    Error,
    TypeError,
    Response: { error: () => response('', { status: 0, type: 'error' }) },
  };
  sandbox.self = Object.assign(sandbox.self, {
    registration: {
      showNotification: (title: string, opts: Record<string, unknown>) => {
        pushed.shown.push({ title, ...opts });
        return Promise.resolve();
      },
    },
    clients: {
      matchAll: () => Promise.resolve(pushed.windows),
      openWindow: (url: string) => {
        pushed.opened.push(url);
        return Promise.resolve(undefined);
      },
    },
  });
  vm.runInNewContext(fillWorker(source, options.list, options.version), sandbox);

  const dispatchLifecycle = async (type: 'install' | 'activate') => {
    const pending: Promise<unknown>[] = [];
    listeners.get(type)?.({ waitUntil: (p: Promise<unknown>) => pending.push(p) });
    await Promise.all(pending);
  };
  const dispatchFetch = async (req: ReturnType<typeof request>) => {
    let responded: Promise<FakeResponse> | undefined;
    listeners.get('fetch')?.({
      request: req,
      respondWith: (p: Promise<FakeResponse>) => {
        responded = p;
      },
    });
    return responded === undefined ? undefined : await responded;
  };
  const dispatchPush = async (data: { json: () => unknown } | null) => {
    const pending: Promise<unknown>[] = [];
    listeners.get('push')?.({ data, waitUntil: (p: Promise<unknown>) => pending.push(p) });
    await Promise.all(pending);
  };
  const dispatchClick = async (data: unknown) => {
    const pending: Promise<unknown>[] = [];
    const notification = { data, closed: 0, close: () => (notification.closed += 1) };
    listeners.get('notificationclick')?.({
      notification,
      waitUntil: (p: Promise<unknown>) => pending.push(p),
    });
    await Promise.all(pending);
    return notification;
  };
  return {
    listeners,
    pushed,
    push: dispatchPush,
    click: dispatchClick,
    install: () => dispatchLifecycle('install'),
    activate: () => dispatchLifecycle('activate'),
    fetch: dispatchFetch,
  };
}

const LIST = [
  '/assets/index-AbCdEf12.js',
  '/assets/index-ZyXwVu98.css',
  '/assets/inter-Qw12Er34.woff2',
];

function setup(extra: Record<string, FakeResponse | string> = {}, version = 'v1') {
  const net = network({
    '/': '<html>shell v1</html>',
    '/assets/index-AbCdEf12.js': 'js',
    '/assets/index-ZyXwVu98.css': 'css',
    '/assets/inter-Qw12Er34.woff2': 'font',
    '/assets/lazy-Lazy1234.js': 'lazy',
    '/api/v1/tasks': '{"secret":1}',
    '/auth/login': 'login',
    '/favicon.ico': 'icon',
    '/manifest.webmanifest': '{}',
    ...extra,
  });
  const store: Store = new Map();
  const worker = loadWorker({ list: LIST, version, net, store });
  const cached = (version2 = version) => [...(store.get(`wrapt-shell-${version2}`)?.keys() ?? [])];
  return { net, store, worker, cached };
}

describe('pwa/sw.js (cache rules, plan decision 6)', () => {
  it('install precaches exactly the injected list and the shell', async () => {
    const { worker, cached } = setup();
    await worker.install();
    expect(cached().sort()).toEqual(['/', ...LIST].sort());
  });

  it('never asks the browser to bypass the HTTP cache with a reload', () => {
    expect(source).not.toContain('reload');
  });

  it('install revalidates the shell with no-cache and fetches the assets without a cache option', async () => {
    const { worker, net } = setup();
    await worker.install();
    expect(net.inits.find((c) => c.path === '/')?.init).toEqual({ cache: 'no-cache' });
    const assets = net.inits.filter((c) => c.path !== '/');
    expect(assets.map((c) => c.path).sort()).toEqual([...LIST].sort());
    for (const call of assets) expect(call.init).toBeUndefined();
  });

  it('install fetches only the injected list, not a lazy chunk that exists on the network', async () => {
    const { worker, net, cached } = setup();
    await worker.install();
    expect(net.calls).not.toContain('/assets/lazy-Lazy1234.js');
    expect(cached()).not.toContain('/assets/lazy-Lazy1234.js');
  });

  it('install ignores a listed file that is not a hashed js, css or woff2 asset', async () => {
    const net = network({
      '/': 'shell',
      '/assets/index-AbCdEf12.js': 'js',
      '/assets/index-AbCdEf12.js.map': 'm',
    });
    const store: Store = new Map();
    const worker = loadWorker({
      list: ['/assets/index-AbCdEf12.js', '/assets/index-AbCdEf12.js.map', '/api/v1/x'],
      version: 'v1',
      net,
      store,
    });
    await worker.install();
    expect([...(store.get('wrapt-shell-v1')?.keys() ?? [])].sort()).toEqual([
      '/',
      '/assets/index-AbCdEf12.js',
    ]);
  });

  it('a failed precache fails the install and stores nothing opaque or non-200', async () => {
    const { worker, store } = setup({
      '/assets/index-AbCdEf12.js': response('x', { status: 500 }),
    });
    await expect(worker.install()).rejects.toThrow(/cannot precache/);
    expect(store.get('wrapt-shell-v1')?.has('/assets/index-AbCdEf12.js')).toBeFalsy();
  });

  it('does not touch /api/ requests: not handled, not stored', async () => {
    const { worker, net, cached } = setup();
    await worker.install();
    const before = cached();
    expect(await worker.fetch(request('/api/v1/tasks'))).toBeUndefined();
    expect(await worker.fetch(request('/api/v1/tasks', { mode: 'navigate' }))).toBeUndefined();
    expect(net.calls).not.toContain('/api/v1/tasks');
    expect(cached()).toEqual(before);
  });

  it('does not touch /auth/ requests, navigations included', async () => {
    const { worker, cached } = setup();
    await worker.install();
    const before = cached();
    expect(await worker.fetch(request('/auth/login'))).toBeUndefined();
    expect(await worker.fetch(request('/auth/login', { mode: 'navigate' }))).toBeUndefined();
    expect(cached()).toEqual(before);
  });

  it('passes a request with an Authorization header through, even for a hashed asset', async () => {
    const { worker } = setup();
    await worker.install();
    const req = request('/assets/index-AbCdEf12.js', { headers: { Authorization: 'Bearer x' } });
    expect(await worker.fetch(req)).toBeUndefined();
  });

  it('passes a POST through', async () => {
    const { worker } = setup();
    await worker.install();
    expect(
      await worker.fetch(request('/assets/index-AbCdEf12.js', { method: 'POST' })),
    ).toBeUndefined();
  });

  it('passes a cross-origin GET through', async () => {
    const { worker } = setup();
    await worker.install();
    const req = request('https://cdn.example/assets/index-AbCdEf12.js');
    expect(await worker.fetch(req)).toBeUndefined();
  });

  it('serves a hashed asset cache-first', async () => {
    const { worker, net } = setup();
    await worker.install();
    net.calls.length = 0;
    net.online = false;
    const res = await worker.fetch(request('/assets/index-AbCdEf12.js'));
    expect(res?.body).toBe('js');
    expect(net.calls).toEqual([]);
  });

  it('stores a hashed asset fetched later (a lazy chunk), once, 200 basic only', async () => {
    const { worker, cached, net } = setup();
    await worker.install();
    const res = await worker.fetch(request('/assets/lazy-Lazy1234.js'));
    expect(res?.body).toBe('lazy');
    expect(cached()).toContain('/assets/lazy-Lazy1234.js');
    net.calls.length = 0;
    await worker.fetch(request('/assets/lazy-Lazy1234.js'));
    expect(net.calls).toEqual([]);
  });

  it('serves a lazy chunk stored on first use when the network is gone', async () => {
    const { worker, net } = setup();
    await worker.install();
    await worker.fetch(request('/assets/lazy-Lazy1234.js'));
    net.online = false;
    const res = await worker.fetch(request('/assets/lazy-Lazy1234.js'));
    expect(res?.body).toBe('lazy');
  });

  it('never stores an opaque or non-200 asset response', async () => {
    const { worker, cached } = setup({
      '/assets/opaque-Opaque123.js': response('', { type: 'opaque' }),
      '/assets/missing-Missing12.js': response('nf', { status: 404 }),
    });
    await worker.install();
    await worker.fetch(request('/assets/opaque-Opaque123.js'));
    await worker.fetch(request('/assets/missing-Missing12.js'));
    expect(cached()).not.toContain('/assets/opaque-Opaque123.js');
    expect(cached()).not.toContain('/assets/missing-Missing12.js');
  });

  it('never stores or handles /favicon.ico and /manifest.webmanifest', async () => {
    const { worker, cached } = setup();
    await worker.install();
    expect(await worker.fetch(request('/favicon.ico'))).toBeUndefined();
    expect(await worker.fetch(request('/manifest.webmanifest'))).toBeUndefined();
    expect(cached()).not.toContain('/favicon.ico');
    expect(cached()).not.toContain('/manifest.webmanifest');
  });

  it('does not treat an unhashed or foreign path under /assets/ as cacheable', async () => {
    const { worker } = setup();
    await worker.install();
    expect(await worker.fetch(request('/assets/logo.png'))).toBeUndefined();
    expect(await worker.fetch(request('/other/assets/index-AbCdEf12.js'))).toBeUndefined();
  });

  it('navigates network first and writes nothing back', async () => {
    const { worker, cached } = setup({
      '/tasks': '<html>fresh</html>',
      '/': '<html>shell v1</html>',
    });
    await worker.install();
    const before = cached();
    const res = await worker.fetch(request('/tasks', { mode: 'navigate' }));
    expect(res?.body).toBe('<html>fresh</html>');
    expect(cached()).toEqual(before);
  });

  it('falls back to the cached shell when the network rejects', async () => {
    const { worker, net } = setup();
    await worker.install();
    net.online = false;
    const res = await worker.fetch(request('/tasks/T-1', { mode: 'navigate' }));
    expect(res?.body).toBe('<html>shell v1</html>');
  });

  it('answers a network error when offline and no shell is stored', async () => {
    const { worker, net } = setup();
    net.online = false;
    const res = await worker.fetch(request('/', { mode: 'navigate' }));
    expect(res?.type).toBe('error');
  });

  it('keeps its own build: old worker, new deployment, offline gives the old shell and its assets', async () => {
    const store: Store = new Map();
    const net = network({
      '/': '<html>shell v1</html>',
      '/assets/index-AbCdEf12.js': 'js v1',
      '/assets/index-ZyXwVu98.css': 'css v1',
      '/assets/inter-Qw12Er34.woff2': 'font',
    });
    const old = loadWorker({ list: LIST, version: 'v1', net, store });
    await old.install();
    // A new deployment replaces the shell and the assets on the server.
    net.routes.set('/', response('<html>shell v2</html>'));
    net.routes.set('/assets/index-AbCdEf12.js', response('js v2'));
    const online = await old.fetch(request('/', { mode: 'navigate' }));
    expect(online?.body).toBe('<html>shell v2</html>');
    net.online = false;
    const shell = await old.fetch(request('/', { mode: 'navigate' }));
    const asset = await old.fetch(request('/assets/index-AbCdEf12.js'));
    expect(shell?.body).toBe('<html>shell v1</html>');
    expect(asset?.body).toBe('js v1');
  });

  it('activate removes older wrapt-shell caches and leaves other caches alone', async () => {
    const { worker, store } = setup();
    store.set('wrapt-shell-old', new Map());
    store.set('wrapt-shell-older', new Map());
    store.set('someone-else', new Map());
    await worker.install();
    await worker.activate();
    expect([...store.keys()].sort()).toEqual(['someone-else', 'wrapt-shell-v1']);
  });

  it('listens for install, activate, fetch, push and notificationclick: no skipWaiting', () => {
    const { worker } = setup();
    expect([...worker.listeners.keys()].sort()).toEqual([
      'activate',
      'fetch',
      'install',
      'notificationclick',
      'push',
    ]);
    expect(source).not.toMatch(/skipWaiting|clients\.claim/);
  });

  it('push shows the notification from the JSON payload and never calls fetch', async () => {
    const { worker, net } = setup();
    await worker.push({
      json: () => ({
        v: 1,
        title: 'Fix login',
        body: 'New activity in Wrapt',
        url: '/r/T-1',
        tag: 'n1',
      }),
    });
    expect(worker.pushed.shown).toHaveLength(1);
    expect(worker.pushed.shown[0]).toMatchObject({
      title: 'Fix login',
      body: 'New activity in Wrapt',
      tag: 'n1',
      data: { url: '/r/T-1' },
    });
    expect(net.calls).toEqual([]);
  });

  it('push with empty or bad data shows the generic text', async () => {
    const { worker, net } = setup();
    await worker.push(null);
    await worker.push({
      json: () => {
        throw new SyntaxError('bad');
      },
    });
    await worker.push({ json: () => 'just a string' });
    expect(worker.pushed.shown).toHaveLength(3);
    for (const shown of worker.pushed.shown) {
      expect(shown).toMatchObject({
        title: 'Wrapt',
        body: 'New activity in Wrapt',
        data: { url: '/' },
      });
    }
    expect(net.calls).toEqual([]);
  });

  it('push stores only a same-origin path as the click target', async () => {
    const { worker } = setup();
    await worker.push({ json: () => ({ title: 'x', url: 'https://evil.example/r/T-1' }) });
    expect(worker.pushed.shown[0]).toMatchObject({ data: { url: '/' } });
  });

  it('notificationclick closes, then focuses and navigates an existing same-origin window', async () => {
    const { worker } = setup();
    const other = fakeWindow('https://other.example/');
    const mine = fakeWindow(`${ORIGIN}/inbox`);
    worker.pushed.windows.push(other, mine);
    const notification = await worker.click({ url: '/r/T-1' });
    expect(notification.closed).toBe(1);
    expect(mine.navigated).toEqual(['/r/T-1']);
    expect(mine.focused).toBe(1);
    expect(other.navigated).toEqual([]);
    expect(worker.pushed.opened).toEqual([]);
  });

  it('notificationclick opens a window when none is open', async () => {
    const { worker } = setup();
    worker.pushed.windows.push(fakeWindow('https://other.example/'));
    await worker.click({ url: '/r/T-1' });
    expect(worker.pushed.opened).toEqual(['/r/T-1']);
  });

  it('notificationclick falls back to / for a cross-origin, malformed or missing url', async () => {
    const { worker } = setup();
    await worker.click({ url: 'https://evil.example/x' });
    await worker.click({ url: 'http://[bad' });
    await worker.click({});
    await worker.click(null);
    expect(worker.pushed.opened).toEqual(['/', '/', '/', '/']);
  });

  it('ships none of the markers budgets.json forbids', () => {
    const budgets = JSON.parse(
      readFileSync(join(import.meta.dirname, '..', 'budgets.json'), 'utf8'),
    ) as {
      mustNotShip: { markers: string[] };
    };
    for (const marker of budgets.mustNotShip.markers) expect(source).not.toContain(marker);
  });
});
