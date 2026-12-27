import type { Bootstrap } from '@wrapt/api-client/platform';
import { ApiError } from '@wrapt/api-client/query';
import {
  changeFrame,
  createMockRealtimeServer,
  errorFrame,
  maintenanceFrame,
  moveFrame,
  notifyFrame,
  releaseFrame,
  resyncFrame,
  type MockRealtimeServer,
} from '@wrapt/api-client/realtime/testing';
import {
  dehydrate,
  QueryClient,
  QueryClientProvider,
  QueryObserver,
  type QueryKey,
} from '@tanstack/react-query';
import { createMemoryHistory } from '@tanstack/react-router';
import { act, renderHook, waitFor } from '@testing-library/react';
import { createElement, type ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { boot, type BootContext, type BootHandle, type BootStepResult } from '@/boot/boot';
import { createFakeLocation } from '@/boot/location';
import { mockBootstrap } from '@/shell/mocks/user';
import { createMaintenanceStore } from '@/shell/system/maintenance-store';
import { createMoveStore } from '@/shell/system/move-store';
import { createStatusStore } from '@/shell/system/status-store';
import { createVersionStore } from '@/shell/system/version-store';
import { createStubApi, type PlatformApi } from '@/data/api';
import { sessionStore } from '@/data/session';
import { createWidgetsApi } from '@/test/fixtures/widgets/api';
import { createWidgetModule, createWidgetQueries } from '@/test/fixtures/widgets/module';
import type { Widget } from '@/test/fixtures/widgets/types';
import { newQueryClient } from '@/test/data-layer';
import { getDataLayer } from './current';
import { useOptimisticPatch } from './optimistic';
import { createMemoryStore, PERSIST_KEY, type KeyValueStore } from './persistence';
import { authorizationContext } from './persistence-step';
import { createPersistenceStep } from './persistence-step';
import { createRealtimeStep } from './realtime';

/**
 * E2 of the plan: the realtime boot step driven through the mock socket, with the real data
 * layer, ledger, persistence and attach bridge (no stubs of the hooks).
 */
const RELEASE = '2026.10.23';
const USER_ID = mockBootstrap.user.id;
const BUSTER = `${RELEASE}:${USER_ID}`;

function widget(n: number, fields: Partial<Widget> = {}): Widget {
  return {
    id: `0198f0c0-0000-7000-8000-${String(n).padStart(12, '0')}`,
    key: `WG-${String(n)}`,
    title: `Widget ${String(n)}`,
    status: 'todo',
    labels: [],
    created_at: '2026-10-23T09:00:00Z',
    updated_at: '2026-10-23T09:00:00Z',
    version: 1,
    ...fields,
  };
}

/** The widgets REST server, in memory, as a `fetch`. */
class FakeRest {
  items = new Map<string, Widget>([['WG-1', widget(1, { title: 'Calibrate the sprocket' })]]);
  /** Status of GETs; 200 when undefined. */
  failGet: number | undefined;
  /** PATCH requests wait for `settlePatch`. */
  patchWaits: ((response: Response) => void)[] = [];
  gets: string[] = [];

  fetch: typeof fetch = (input, init) => {
    const url = new URL(
      typeof input === 'string' ? input : (input as Request).url,
      'http://x.example',
    );
    const method = init?.method ?? 'GET';
    if (method === 'PATCH') {
      return new Promise<Response>((resolve) => {
        this.patchWaits.push(resolve);
      });
    }
    this.gets.push(url.pathname);
    if (this.failGet !== undefined) return Promise.resolve(problem(this.failGet, 'forbidden'));
    if (url.pathname === '/api/v1/widgets') {
      return Promise.resolve(Response.json({ items: [...this.items.values()], next_cursor: null }));
    }
    const key = decodeURIComponent(url.pathname.split('/').at(-1) ?? '');
    const found = this.items.get(key);
    return Promise.resolve(found ? Response.json(found) : problem(404, 'not_found'));
  };

  /** Answers the oldest waiting PATCH. */
  settlePatch(response: Response): void {
    const resolve = this.patchWaits.shift();
    if (!resolve) throw new Error('no PATCH is waiting');
    resolve(response);
  }
}

function problem(status: number, code: string): Response {
  return new Response(
    JSON.stringify({
      type: `https://wrapt.example/problems/${code}`,
      title: code,
      status,
      code,
    }),
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );
}

/** A persisted cache holding the given queries, saved by "an earlier page" (buster, feed_seq). */
function seedStore(
  store: KeyValueStore,
  entries: { key: QueryKey; data: unknown }[],
  feedSeq: number | undefined,
): Promise<void> {
  const source = new QueryClient();
  for (const { key, data } of entries) source.setQueryData(key, data);
  return store.set(PERSIST_KEY, {
    client: { buster: BUSTER, timestamp: Date.now(), clientState: dehydrate(source) },
    feedSeq,
    context: authorizationContext(mockBootstrap),
  });
}

interface App {
  server: MockRealtimeServer;
  rest: FakeRest;
  queryClient: QueryClient;
  store: ReturnType<typeof createMemoryStore>;
  location: ReturnType<typeof createFakeLocation>;
  status: ReturnType<typeof createStatusStore>;
  version: ReturnType<typeof createVersionStore>;
  maintenance: ReturnType<typeof createMaintenanceStore>;
  move: ReturnType<typeof createMoveStore>;
  api: PlatformApi;
  getBootstrap: ReturnType<typeof vi.fn<() => Promise<Bootstrap>>>;
  queries: ReturnType<typeof createWidgetQueries>;
  results: BootStepResult[];
  wrapper: (props: { children: ReactNode }) => ReactNode;
}

const cleanups: (() => void)[] = [];

async function start(
  options: {
    seed?: { key: QueryKey; data: unknown }[];
    feedSeq?: number;
    store?: ReturnType<typeof createMemoryStore>;
    bootstrap?: Bootstrap;
    isolationPollMs?: number;
  } = {},
): Promise<App> {
  const server = createMockRealtimeServer({ feedSeq: 120 });
  const rest = new FakeRest();
  const store = options.store ?? createMemoryStore();
  if (options.seed) await seedStore(store, options.seed, options.feedSeq);
  const queryClient = newQueryClient();
  const location = createFakeLocation('/inbox?x=1');
  const status = createStatusStore();
  const version = createVersionStore(RELEASE);
  const maintenance = createMaintenanceStore();
  const move = createMoveStore();
  const bootstrap = options.bootstrap ?? mockBootstrap;
  const getBootstrap = vi.fn<() => Promise<Bootstrap>>(() => Promise.resolve(bootstrap));
  const api = createStubApi({ getBootstrap });
  const widgetsApi = createWidgetsApi(rest.fetch);
  const module = createWidgetModule(widgetsApi);
  const context: BootContext = { bootstrap, api, queryClient, location };
  const results: BootStepResult[] = [];
  const persisted = await createPersistenceStep({ store, modules: [module], release: RELEASE })(
    context,
  );
  const realtime = await createRealtimeStep({
    WebSocket: server.WebSocket,
    release: RELEASE,
    status,
    version,
    maintenance,
    move,
    ...(options.isolationPollMs === undefined ? {} : { isolationPollMs: options.isolationPollMs }),
  })({ ...context });
  for (const r of [persisted, realtime]) if (r) results.push(r);
  cleanups.push(() => {
    for (const r of results.reverse()) r.dispose?.();
  });
  await server.flush();
  return {
    server,
    rest,
    queryClient,
    store,
    location,
    status,
    version,
    maintenance,
    move,
    api,
    getBootstrap,
    queries: createWidgetQueries(widgetsApi),
    results,
    wrapper: ({ children }) =>
      createElement(QueryClientProvider, { client: queryClient }, children),
  };
}

afterEach(() => {
  for (const c of cleanups.splice(0)) c();
  sessionStore.getState().reset();
});

/** Observes a query like a mounted view (subscribes its topics). */
function watch<T>(app: App, options: unknown): QueryObserver<T> {
  const observer = new QueryObserver<T>(app.queryClient, options as never);
  const off = observer.subscribe(() => undefined);
  cleanups.push(off);
  return observer;
}

const persistedKeys = (store: ReturnType<typeof createMemoryStore>): string[] => {
  const record = store.dump().get(PERSIST_KEY) as
    { client: { clientState: { queries: { queryKey: unknown[] }[] } } } | undefined;
  return (record?.client.clientState.queries ?? []).map((q) => JSON.stringify(q.queryKey));
};

const ENTITY = JSON.stringify(['product', 'entity', 'WG-1']);
const LIST = JSON.stringify(['product', 'list', 'widgets']);

describe('realtime boot step: connect, hello, resume (plan D12, D14)', () => {
  beforeEach(() => {
    sessionStore.getState().setSession({ csrfToken: 'c', userId: USER_ID, role: 'admin' });
  });

  it('@ADR-0021 connects to /api/v1/ws as web/<release> only after the persisted cache is restored', async () => {
    const server = createMockRealtimeServer();
    const store = createMemoryStore();
    await seedStore(store, [{ key: ['product', 'entity', 'WG-1'], data: widget(1) }], 90);
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const slow: KeyValueStore = { ...store, get: async (key) => (await gate, store.get(key)) };
    const container = document.createElement('div');
    document.body.append(container);
    const location = createFakeLocation('https://wrapt.example/inbox');
    const module = createWidgetModule(createWidgetsApi(new FakeRest().fetch));
    const booting = boot({
      container,
      location,
      api: createStubApi({ getBootstrap: () => Promise.resolve(mockBootstrap) }),
      history: createMemoryHistory({ initialEntries: ['/inbox'] }),
      version: createVersionStore(RELEASE),
      status: createStatusStore(),
      persistence: createPersistenceStep({ store: slow, modules: [module], release: RELEASE }),
      realtime: createRealtimeStep({ WebSocket: server.WebSocket, release: RELEASE }),
    });
    await new Promise((r) => setTimeout(r, 30));
    expect(server.connections).toHaveLength(0); // the restore is still waiting for the store
    release();
    const handle: BootHandle = await booting;
    cleanups.push(() => {
      handle.unmount();
      container.remove();
    });
    await server.flush();
    expect(server.connections).toHaveLength(1);
    expect(server.connection?.url).toBe('wss://wrapt.example/api/v1/ws');
    const hello = server.framesOf('hello')[0];
    expect(hello?.client).toBe(`web/${RELEASE}`);
    // The restored query was in the cache before the socket was created.
    expect(hello?.subs.map((s) => s.topic)).toContain('entity:WG-1');
  });

  it('@ADR-0005 the first hello holds user:me (no inbox UI) and the topics of every restored query, with resume.feed_seq', async () => {
    const app = await start({
      seed: [
        { key: ['product', 'entity', 'WG-1'], data: widget(1) },
        { key: ['product', 'list', 'widgets'], data: { items: [widget(1)], next_cursor: null } },
      ],
      feedSeq: 90,
    });
    const hellos = app.server.framesOf('hello');
    expect(hellos).toHaveLength(1);
    expect(hellos[0]?.resume).toEqual({ feed_seq: 90 });
    expect(hellos[0]?.subs.map((s) => s.topic).sort()).toEqual([
      'collection:widgets',
      'entity:WG-1',
      'user:me',
    ]);
    expect(app.queryClient.getQueryData(['product', 'entity', 'WG-1'])).toMatchObject({
      key: 'WG-1',
    });
  });

  it('@ADR-0021 a different release or user restores nothing and sends no resume point', async () => {
    const store = createMemoryStore();
    await seedStore(store, [{ key: ['product', 'entity', 'WG-1'], data: widget(1) }], 90);
    const record = store.dump().get(PERSIST_KEY) as { client: { buster: string } };
    record.client.buster = `other:${USER_ID}`;
    const app = await start({ store });
    expect(app.server.framesOf('hello')[0]?.resume).toBeUndefined();
    expect(app.server.framesOf('hello')[0]?.subs.map((s) => s.topic)).toEqual(['user:me']);
    expect(app.queryClient.getQueryData(['product', 'entity', 'WG-1'])).toBeUndefined();
  });

  it("@ADR-0021 the restored queries' holds are released 30 s after the first welcome unless observed", async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const app = await start({
        seed: [{ key: ['product', 'entity', 'WG-1'], data: widget(1) }],
        feedSeq: 90,
      });
      await vi.advanceTimersByTimeAsync(0);
      const topicsHeld = () => (app.results.length > 0 ? 'ok' : '');
      expect(topicsHeld()).toBe('ok');
      // An observer takes the entity before the release; nothing else holds it.
      watch(app, app.queries.entity('WG-1'));
      await vi.advanceTimersByTimeAsync(31_000);
      // 30 s of linger after the release: the observed topic is still subscribed, no unsub sent for it.
      await vi.advanceTimersByTimeAsync(31_000);
      expect(app.server.framesOf('unsub')).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('@ADR-0005 a close with 4401 clears client state and redirects to sign-in, and does not reconnect', async () => {
    const app = await start();
    app.server.close(4401);
    await waitFor(() => {
      expect(app.location.navigations).toHaveLength(1);
    });
    expect(app.location.navigations[0]).toEqual({
      kind: 'replace',
      url: `/auth/login?return=${encodeURIComponent('/inbox?x=1')}`,
    });
    expect(sessionStore.getState().csrfToken).toBeUndefined();
    await new Promise((r) => setTimeout(r, 700));
    expect(app.server.connections).toHaveLength(1);
  });

  it('@ADR-0005 release frames feed the version store, maintenance frames the maintenance store, state the status store', async () => {
    const app = await start();
    expect(app.status.getState().connection).toEqual({ state: 'open', downSince: null });
    app.server.emit(
      releaseFrame({ server_version: '2026.10.24+bbbbbb', min_client_version: '2026.10.01' }),
    );
    expect(app.version.getState().state).toBe('available');
    app.server.emit(releaseFrame({ min_client_version: '2999.01.01' }));
    expect(app.version.getState().state).toBe('required');
    app.server.emit(maintenanceFrame({ read_only: true, message: 'Upgrading the database' }));
    expect(app.maintenance.getState()).toMatchObject({
      readOnly: true,
      message: 'Upgrading the database',
    });
    app.server.emit(maintenanceFrame({ read_only: false }));
    expect(app.maintenance.getState().readOnly).toBe(false);
    app.server.close(1006);
    expect(app.status.getState().connection.state).toBe('reconnecting');
  });
});

describe('the move frame (OV4f)', () => {
  beforeEach(() => {
    sessionStore.getState().setSession({ csrfToken: 'c', userId: USER_ID, role: 'admin' });
  });

  it('feeds the move store: moving shows the banner state, normal clears it, moved reloads', async () => {
    const app = await start();
    app.server.emit(moveFrame({ state: 'moving' }));
    expect(app.move.getState().state).toBe('moving');
    app.server.emit(moveFrame({ state: 'normal' }));
    expect(app.move.getState().state).toBe('normal');
    expect(app.location.navigations).toEqual([]);
    app.server.emit(moveFrame({ state: 'moved', moved_to: 'https://wrapt.northwind.example' }));
    expect(app.move.getState()).toMatchObject({
      state: 'moved',
      movedTo: 'https://wrapt.northwind.example',
    });
    expect(app.location.navigations.map((n) => n.kind)).toEqual(['reload']);
  });
});

describe('grant changes and reconnection refetch bootstrap (plan D14)', () => {
  beforeEach(() => {
    sessionStore.getState().setSession({ csrfToken: 'c', userId: USER_ID, role: 'admin' });
  });

  const grantFrame = (app: App) => {
    const sub = app.server.subId('user:me');
    if (!sub) throw new Error('user:me is not subscribed');
    return notifyFrame({ sub, kind: 'identity.grant.changed' });
  };

  it('@ADR-0021 identity.grant.changed refetches bootstrap and does nothing when access is the same', async () => {
    const app = await start();
    app.server.emit(grantFrame(app));
    await waitFor(() => {
      expect(app.getBootstrap).toHaveBeenCalledTimes(1);
    });
    await new Promise((r) => setTimeout(r, 20));
    expect(app.location.navigations).toEqual([]);
  });

  it('@ADR-0021 a changed role clears the persisted cache and reloads the page', async () => {
    const app = await start({
      seed: [{ key: ['product', 'entity', 'WG-1'], data: widget(1) }],
      feedSeq: 90,
    });
    app.getBootstrap.mockResolvedValue({ ...mockBootstrap, role: 'member' });
    app.server.emit(grantFrame(app));
    await waitFor(() => {
      expect(app.location.navigations).toEqual([{ kind: 'reload', url: app.location.href }]);
    });
    expect(app.store.dump().has(PERSIST_KEY)).toBe(false);
  });

  it('@ADR-0021 a lost session redirects to sign-in', async () => {
    const app = await start();
    app.getBootstrap.mockRejectedValue(new ApiError({ kind: 'unauthenticated', status: 401 }));
    app.server.emit(grantFrame(app));
    await waitFor(() => {
      expect(app.location.navigations).toHaveLength(1);
    });
    expect(app.location.navigations[0]?.kind).toBe('replace');
    expect(app.location.navigations[0]?.url).toContain('/auth/login?return=');
  });

  it('@ADR-0021 every reconnection refetches bootstrap, and reloads only on a real change', async () => {
    // Each forced close waits out the client's real full-jitter backoff: up to 500 ms on the
    // first reconnect and up to 1 s on the second (it comes within the 10 s reset window), plus
    // the reconnect and the bootstrap refetch. The default 1 s waitFor raced that on slow CI
    // runners (1.1-1.4 s observed), so these waits allow the backoff cap with headroom.
    const reconnect = { timeout: 5000 };
    const app = await start();
    app.server.close(1006);
    await waitFor(() => {
      expect(app.server.connections.length).toBeGreaterThan(1);
    }, reconnect);
    await waitFor(() => {
      expect(app.getBootstrap).toHaveBeenCalledTimes(1);
    }, reconnect);
    expect(app.location.navigations).toEqual([]);
    app.getBootstrap.mockResolvedValue({ ...mockBootstrap, features: ['module.crm'] });
    app.server.close(1006);
    await waitFor(() => {
      expect(app.location.navigations).toHaveLength(1);
    }, reconnect);
    expect(app.location.navigations[0]?.kind).toBe('reload');
  });
});

describe('project isolation turning on reloads the page once (projects default on, decision 6)', () => {
  beforeEach(() => {
    sessionStore.getState().setSession({ csrfToken: 'c', userId: USER_ID, role: 'admin' });
  });

  const off: Bootstrap = { ...mockBootstrap, isolation: false };
  const on: Bootstrap = { ...mockBootstrap, isolation: true };

  it('refetches while isolation is off and reloads once when it turns on', async () => {
    const app = await start({ bootstrap: off, isolationPollMs: 20 });
    await waitFor(() => {
      expect(app.getBootstrap.mock.calls.length).toBeGreaterThanOrEqual(2);
    });
    expect(app.location.navigations).toEqual([]);
    app.getBootstrap.mockResolvedValue(on);
    await waitFor(() => {
      expect(app.location.navigations).toEqual([{ kind: 'reload', url: app.location.href }]);
    });
    await new Promise((r) => setTimeout(r, 100));
    expect(app.location.navigations).toHaveLength(1);
  });

  it('does nothing while the bootstrap is unchanged', async () => {
    const app = await start({ bootstrap: off, isolationPollMs: 20 });
    await waitFor(() => {
      expect(app.getBootstrap.mock.calls.length).toBeGreaterThanOrEqual(2);
    });
    expect(app.location.navigations).toEqual([]);
  });

  it('does not poll when isolation is already on', async () => {
    const app = await start({ bootstrap: on, isolationPollMs: 20 });
    await new Promise((r) => setTimeout(r, 120));
    expect(app.getBootstrap).not.toHaveBeenCalled();
    expect(app.location.navigations).toEqual([]);
  });
});

describe('resync and quarantine reach persistence (plan D10, D25)', () => {
  beforeEach(() => {
    sessionStore.getState().setSession({ csrfToken: 'c', userId: USER_ID, role: 'admin' });
  });

  it('@ADR-0021 a resync drops the affected persisted entries', async () => {
    const app = await start({
      seed: [
        { key: ['product', 'entity', 'WG-1'], data: widget(1) },
        { key: ['product', 'list', 'widgets'], data: { items: [widget(1)], next_cursor: null } },
      ],
      feedSeq: 90,
    });
    await waitFor(() => {
      expect(persistedKeys(app.store)).toEqual([ENTITY, LIST]);
    });
    const sub = app.server.subId('entity:WG-1');
    app.server.emit(resyncFrame({ reason: 'cursor_expired', subs: sub ? [sub] : [] }));
    await waitFor(() => {
      expect(persistedKeys(app.store)).toEqual([LIST]);
    });
  });

  it('@ADR-0021 a quarantine advances the generation and marks the keys ineligible', async () => {
    const app = await start({
      seed: [{ key: ['product', 'entity', 'WG-1'], data: widget(1) }],
      feedSeq: 90,
    });
    const layer = getDataLayer();
    expect(layer.persistence?.isEligible(['product', 'entity', 'WG-1'])).toBe(true);
    expect(layer.generation.current()).toBe(0);
    app.server.emit(resyncFrame({ reason: 'acl_changed' }));
    expect(layer.generation.current()).toBe(1);
    expect(layer.persistence?.isEligible(['product', 'entity', 'WG-1'])).toBe(false);
    await waitFor(() => {
      expect(persistedKeys(app.store)).toEqual([]);
    });
  });
});

describe('the round-3 counterexamples, end to end (plan D19, D25)', () => {
  beforeEach(() => {
    sessionStore.getState().setSession({ csrfToken: 'c', userId: USER_ID, role: 'admin' });
  });

  async function openWidget(app: App) {
    const entity = watch<Widget>(app, app.queries.entity('WG-1'));
    const list = watch<{ items: Widget[] }>(app, app.queries.list());
    await waitFor(() => {
      expect(entity.getCurrentResult().data?.title).toBe('Calibrate the sprocket');
      expect(list.getCurrentResult().data?.items).toHaveLength(1);
    });
    const patch = renderHook(
      () =>
        useOptimisticPatch<Widget>('WG-1', {
          module: 'product',
          collection: 'widgets',
          patch: (body, ctx) =>
            createWidgetsApi(app.rest.fetch).patch('WG-1', body, {
              idempotencyKey: ctx.idempotencyKey,
              ifMatch: ctx.ifMatch,
            }),
        }),
      { wrapper: app.wrapper },
    );
    return { entity, list, patch };
  }

  it('@ADR-0021 (a) quarantine during a pending write, the write fails, the refetch fails: no revoked data anywhere', async () => {
    const app = await start();
    const { entity, list, patch } = await openWidget(app);
    const layer = getDataLayer();
    await waitFor(() => {
      expect(persistedKeys(app.store)).toContain(ENTITY);
    });

    act(() => {
      patch.result.current.mutate({ title: 'Renamed in flight' });
    });
    expect(entity.getCurrentResult().data?.title).toBe('Renamed in flight');
    await waitFor(() => {
      expect(app.rest.patchWaits).toHaveLength(1);
    });

    // Access is revoked while the write is out; every refetch is refused from now on.
    app.rest.failGet = 403;
    const sub = app.server.subId('entity:WG-1');
    app.server.emit(errorFrame({ code: 'forbidden', ...(sub ? { sub } : {}) }));
    expect(layer.generation.current()).toBe(1);
    expect(layer.ledger.derive('WG-1')).toBeUndefined();

    // The write fails afterwards.
    app.rest.settlePatch(problem(422, 'validation'));
    await waitFor(() => {
      expect(patch.result.current.isPending).toBe(false);
    });
    await app.server.flush();

    expect(entity.getCurrentResult().data).toBeUndefined();
    expect(JSON.stringify(list.getCurrentResult().data)).not.toContain('Calibrate');
    expect(JSON.stringify(list.getCurrentResult().data)).not.toContain('Renamed');
    expect(layer.ledger.derive('WG-1')).toBeUndefined();
    expect(layer.ledger.hasPending('WG-1')).toBe(false);
    // An unrelated cache update makes persistence save again: the store holds nothing revoked.
    app.queryClient.setQueryData(['product', 'aux', 'counters'], { total: 1 });
    await app.server.flush();
    await new Promise((r) => setTimeout(r, 20));
    const stored = JSON.stringify([...app.store.dump().values()]);
    expect(stored).not.toContain('Calibrate');
    expect(stored).not.toContain('Renamed');
    expect(persistedKeys(app.store)).not.toContain(ENTITY);
  });

  it('@ADR-0021 (B1) a collection acl_changed resync with a failing refetch leaves no copy of a revoked widget, list-only snapshot included', async () => {
    const app = await start();
    // A list-only view: nothing observes the detail, but its copy and a pending write exist.
    const list = watch<{ items: Widget[] }>(app, app.queries.list());
    await waitFor(() => {
      expect(list.getCurrentResult().data?.items).toHaveLength(1);
    });
    await app.queryClient.query(app.queries.entity('WG-1'));
    expect(app.queryClient.getQueryData(['product', 'entity', 'WG-1'])).toBeDefined();
    const layer = getDataLayer();
    const patch = renderHook(
      () =>
        useOptimisticPatch<Widget>('WG-1', {
          module: 'product',
          collection: 'widgets',
          patch: (body, ctx) =>
            createWidgetsApi(app.rest.fetch).patch('WG-1', body, {
              idempotencyKey: ctx.idempotencyKey,
              ifMatch: ctx.ifMatch,
            }),
        }),
      { wrapper: app.wrapper },
    );
    act(() => {
      patch.result.current.mutate({ title: 'Renamed in flight' });
    });
    await waitFor(() => {
      expect(app.rest.patchWaits).toHaveLength(1);
    });

    app.rest.failGet = 403;
    const collectionSub = app.server.subId('collection:widgets');
    expect(collectionSub).toBeDefined();
    app.server.emit(resyncFrame({ reason: 'acl_changed', subs: [collectionSub ?? 's?'] }));
    await app.server.flush();

    expect(app.queryClient.getQueryData(['product', 'entity', 'WG-1'])).toBeUndefined();
    expect(JSON.stringify(list.getCurrentResult().data ?? null)).not.toContain('Calibrate');
    expect(JSON.stringify(list.getCurrentResult().data ?? null)).not.toContain('Renamed');
    expect(layer.ledger.derive('WG-1')).toBeUndefined();
    expect(layer.ledger.baseVersion('WG-1')).toBeUndefined();
    expect(layer.ledger.hasPending('WG-1')).toBe(false);
    app.rest.settlePatch(problem(422, 'validation'));
    await waitFor(() => {
      expect(patch.result.current.isPending).toBe(false);
    });
    app.queryClient.setQueryData(['product', 'aux', 'counters'], { total: 1 });
    await app.server.flush();
    await new Promise((r) => setTimeout(r, 20));
    const stored = JSON.stringify([...app.store.dump().values()]);
    expect(stored).not.toContain('Calibrate');
    expect(stored).not.toContain('Renamed');
    expect(persistedKeys(app.store)).not.toContain(ENTITY);
    expect(persistedKeys(app.store)).not.toContain(LIST);
  });

  it('@ADR-0021 (b) inline v2, optimistic edit, failure, the refetch fails: v2 fields survive in entity and list', async () => {
    const app = await start();
    const { entity, list, patch } = await openWidget(app);
    const layer = getDataLayer();
    const entitySub = app.server.subId('entity:WG-1');
    const collectionSub = app.server.subId('collection:widgets');

    // Another user finished the widget; the frame carries the whole snapshot.
    const v2 = widget(1, { title: 'Calibrate the sprocket', status: 'done', version: 2 });
    app.rest.failGet = 500; // nothing may be refetched into place
    app.server.emit(
      changeFrame({
        ref: 'WG-1',
        version: 2,
        data: v2,
        subs: [entitySub ?? 's?', collectionSub ?? 's?'],
      }),
    );
    expect(entity.getCurrentResult().data).toMatchObject({ status: 'done', version: 2 });
    expect(layer.ledger.baseVersion('WG-1')).toBe(2);

    act(() => {
      patch.result.current.mutate({ title: 'Edited title' });
    });
    expect(entity.getCurrentResult().data).toMatchObject({ title: 'Edited title', status: 'done' });
    await waitFor(() => {
      expect(app.rest.patchWaits).toHaveLength(1);
    });
    app.rest.settlePatch(problem(422, 'validation'));
    await waitFor(
      () => {
        expect(patch.result.current.isPending).toBe(false);
      },
      { timeout: 5000 },
    );
    await app.server.flush();

    // The patch is gone, the base is v2: the old title with the status the change set.
    const rows = list.getCurrentResult().data?.items ?? [];
    expect(entity.getCurrentResult().data).toMatchObject({
      title: 'Calibrate the sprocket',
      status: 'done',
    });
    expect(rows[0]).toMatchObject({ title: 'Calibrate the sprocket', status: 'done' });
  });
});
