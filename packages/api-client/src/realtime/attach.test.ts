import { QueryClient, QueryObserver, type QueryKey } from '@tanstack/query-core';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  attachToQueryClient,
  defaultTopicsFor,
  type AttachOptions,
  type Attachment,
} from './attach.ts';
import { RealtimeClient, TIMING } from './client.ts';
import {
  changeFrame,
  createMockRealtimeServer,
  errorFrame,
  linkChangeFrame,
  notifyFrame,
  resyncFrame,
  type MockRealtimeServer,
} from './testing/index.ts';
import { auxKey, entityKey, listKey } from '../query/keys.ts';

interface Row {
  ref: string;
  id: string;
  version: number;
  updated_at: string;
  title: string;
}
const row = (ref: string, version: number, title = ref): Row => ({
  ref,
  id: `id-${ref}`,
  version,
  updated_at: '2026-10-23T10:00:00Z',
  title,
});

let server: MockRealtimeServer;
let qc: QueryClient;
let client: RealtimeClient;
let attachment: Attachment;
const advance = (ms: number) => vi.advanceTimersByTimeAsync(ms);

const registry = {
  entityFor: (ref: string) => {
    if (ref.startsWith('T-')) return { module: 'tasks', collection: 'tasks' };
    if (ref.startsWith('D-')) return { module: 'crm', collection: 'deals' };
    if (ref.startsWith('TH-')) return { module: 'threads', collection: 'threads' };
    return undefined;
  },
};

async function setup(options: AttachOptions = {}, clientOptions: { resumeFeedSeq?: number } = {}) {
  server = createMockRealtimeServer();
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  client = new RealtimeClient({
    url: 'ws://localhost/api/v1/ws',
    client: 'web/test',
    WebSocket: server.WebSocket,
    random: () => 0.5,
    onlineTarget: new EventTarget(),
    visibilityTarget: new EventTarget(),
    ...clientOptions,
  });
  attachment = attachToQueryClient(qc, client, registry, options);
  client.connect();
  await advance(0);
}

/** Observes a query (so it fetches and subscribes). */
function observe<T>(
  queryKey: QueryKey,
  queryFn: () => Promise<T> | T,
  enabled = true,
  staleTime = 30_000,
) {
  const observer = new QueryObserver(qc, { queryKey, queryFn, staleTime, enabled });
  const unsubscribe = observer.subscribe(() => undefined);
  return { observer, unsubscribe };
}

const subTopics = () => server.framesOf('sub').map((s) => s.topic);

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(new Date('2026-10-23T10:00:00Z'));
});
afterEach(() => {
  attachment.detach();
  qc.clear();
  vi.useRealTimers();
});

describe('subscriptions follow observers', () => {
  it('subscribes on the first observer and unsubscribes 30 s after the last one leaves', async () => {
    await setup();
    const a = observe(entityKey('tasks', 'T-1'), () => row('T-1', 1));
    const b = observe(entityKey('tasks', 'T-1'), () => row('T-1', 1));
    await advance(0);
    expect(subTopics()).toEqual(['entity:T-1']);
    a.unsubscribe();
    await advance(60_000);
    expect(server.framesOf('unsub')).toHaveLength(0);
    b.unsubscribe();
    await advance(30_000);
    expect(server.framesOf('unsub')).toHaveLength(1);
  });

  it('maps lists, links, inbox and activity by the default convention', () => {
    expect(defaultTopicsFor(entityKey('tasks', 'T-1'))).toEqual(['entity:T-1']);
    expect(defaultTopicsFor(listKey('crm', 'deals', { page: 1 }))).toEqual(['collection:deals']);
    expect(defaultTopicsFor(auxKey('shell', 'links', 'M-41'))).toEqual(['links:M-41']);
    expect(defaultTopicsFor(auxKey('shell', 'inbox'))).toEqual(['user:me']);
    expect(defaultTopicsFor(listKey('shell', 'inbox'))).toEqual(['user:me']);
    expect(defaultTopicsFor(listKey('shell', 'activity', {}))).toEqual(['activity:home']);
    expect(defaultTopicsFor(listKey('shell', 'activity', { ref: 'T-1' }))).toEqual([
      'activity:T-1',
    ]);
    expect(defaultTopicsFor(listKey('shell', 'sessions'))).toEqual([]);
    expect(defaultTopicsFor(auxKey('threads', 'counts'))).toEqual(['collection:threads']);
    expect(defaultTopicsFor(auxKey('threads', 'options'))).toEqual([]);
    expect(defaultTopicsFor(auxKey('campaigns', 'calendar', { from: '2026-10-01' }))).toEqual([
      'collection:campaigns',
    ]);
    expect(defaultTopicsFor(auxKey('campaigns', 'portfolio', {}))).toEqual([
      'collection:campaigns',
    ]);
    for (const name of [
      'import-accounts',
      'import-objects',
      'import-unattributed',
      'import-connectors',
    ]) {
      expect(defaultTopicsFor(auxKey('campaigns', name, { project: 'halcyon' }))).toEqual([
        'collection:campaigns',
      ]);
    }
    expect(defaultTopicsFor(auxKey('campaigns', 'goals', 'MC-1'))).toEqual([]);
    expect(defaultTopicsFor(auxKey('campaigns', 'import', 'MC-1'))).toEqual([]);
    expect(defaultTopicsFor(['analytics', 'q', {}])).toEqual([]);
  });

  it('collapses more than 50 entity topics of a collection and expands again at 40', async () => {
    await setup();
    const obs = Array.from({ length: 51 }, (_, i) =>
      observe(entityKey('tasks', `T-${String(i)}`), () => row(`T-${String(i)}`, 1), false),
    );
    await advance(0);
    expect(client.topics).toEqual(['collection:tasks']);
    for (const o of obs.slice(0, 10)) o.unsubscribe(); // 41 left: still collapsed
    expect(client.topics).toEqual(['collection:tasks']);
    obs[10]?.unsubscribe(); // 40 left: expand
    expect(client.topics).toHaveLength(40);
    expect(client.topics).not.toContain('collection:tasks');
    await advance(60_000);
    const frames = server.allFrames();
    const times = frames.map((f) => f.at);
    const maxIn = Math.max(...times.map((t) => times.filter((u) => u >= t && u < t + 1000).length));
    expect(maxIn).toBeLessThanOrEqual(15);
  });

  it('holdTopicsFor subscribes restored queries before connect', async () => {
    server = createMockRealtimeServer();
    qc = new QueryClient();
    client = new RealtimeClient({
      url: 'ws://x/',
      client: 'web/test',
      WebSocket: server.WebSocket,
      resumeFeedSeq: 9,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    attachment = attachToQueryClient(qc, client, registry);
    const release = attachment.holdTopicsFor([
      entityKey('tasks', 'T-7'),
      listKey('tasks', 'tasks'),
    ]);
    client.connect();
    await advance(0);
    expect(server.framesOf('hello')[0]?.subs.map((s) => s.topic)).toEqual([
      'entity:T-7',
      'collection:tasks',
    ]);
    release();
  });
});

describe('change frames', () => {
  it('link changes invalidate only the links queries', async () => {
    await setup();
    const links = observe(
      auxKey('shell', 'links', 'M-41'),
      vi.fn(() => ['x']),
    );
    const entity = observe(
      entityKey('tasks', 'T-1'),
      vi.fn(() => row('T-1', 1)),
    );
    const list = observe(
      listKey('tasks', 'tasks'),
      vi.fn(() => ({ items: [row('T-1', 1)] })),
    );
    await advance(1000);
    const linksFn = links.observer.options.queryFn as ReturnType<typeof vi.fn>;
    const entityFn = entity.observer.options.queryFn as ReturnType<typeof vi.fn>;
    const listFn = list.observer.options.queryFn as ReturnType<typeof vi.fn>;
    for (const f of [linksFn, entityFn, listFn]) f.mockClear();
    const sub = server.subId('links:M-41');
    server.emit(
      linkChangeFrame({ ref: 'L-9', subs: [sub ?? ''], event_type: 'graph.link.created' }),
    );
    server.emit(
      linkChangeFrame({
        ref: 'L-9',
        subs: [sub ?? ''],
        event_type: 'graph.link.deleted',
        op: 'deleted',
      }),
    );
    await advance(1000);
    expect(linksFn).toHaveBeenCalled();
    expect(entityFn).not.toHaveBeenCalled();
    expect(listFn).not.toHaveBeenCalled();
    expect(qc.getQueryData(entityKey('tasks', 'T-1'))).toBeDefined();
  });

  it('a link frame never removes an endpoint entity even with op deleted', async () => {
    await setup();
    observe(auxKey('shell', 'links', 'M-41'), () => ['x']);
    qc.setQueryData(entityKey('tasks', 'T-1'), row('T-1', 1));
    await advance(1000);
    server.emit(
      linkChangeFrame({
        ref: 'T-1',
        op: 'deleted',
        subs: [server.subId('links:M-41') ?? ''],
        event_type: 'graph.link.deleted',
      }),
    );
    await advance(1000);
    expect(qc.getQueryData(entityKey('tasks', 'T-1'))).toBeDefined();
  });

  it('a pending mutation defers the entity invalidation until settled()', async () => {
    const onDeferred = vi.fn();
    const hasPending = vi.fn(() => true);
    await setup({ pending: { isPendingOrRecent: () => false, hasPending }, onDeferred });
    const fn = vi.fn(() => row('T-1', 1));
    observe(entityKey('tasks', 'T-1'), fn);
    await advance(1000);
    fn.mockClear();
    server.emit(changeFrame({ ref: 'T-1', subs: [server.subId('entity:T-1') ?? ''], version: 5 }));
    await advance(1000);
    expect(fn).not.toHaveBeenCalled();
    expect(onDeferred).toHaveBeenCalledWith('T-1');
    hasPending.mockReturnValue(false);
    attachment.settled('T-1');
    await advance(1000);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it('own echo (pending or settled within 60 s) causes no invalidation', async () => {
    await setup({ pending: { isPendingOrRecent: (k) => k === 'KEY-1', hasPending: () => false } });
    const fn = vi.fn(() => row('T-1', 1));
    observe(entityKey('tasks', 'T-1'), fn);
    observe(
      listKey('tasks', 'tasks'),
      vi.fn(() => ({ items: [] })),
    );
    await advance(1000);
    fn.mockClear();
    const subs = server.subIds('entity:T-1', 'collection:tasks');
    server.emit(changeFrame({ ref: 'T-1', subs, version: 9, client_key: 'KEY-1' }));
    await advance(1000);
    expect(fn).not.toHaveBeenCalled();
  });

  it('ignores a frame whose version the cache already has; refetches once for an older cache', async () => {
    await setup();
    const fn = vi.fn(() => row('T-1', 3));
    observe(entityKey('tasks', 'T-1'), fn);
    await advance(1000);
    fn.mockClear();
    const subs = [server.subId('entity:T-1') ?? ''];
    server.emit(changeFrame({ ref: 'T-1', subs, version: 3 }));
    server.emit(changeFrame({ ref: 'T-1', subs, version: 2 }));
    await advance(1000);
    expect(fn).not.toHaveBeenCalled();
    server.emit(changeFrame({ ref: 'T-1', subs, version: 4 }));
    await advance(1000);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it('M2: a cached entity at the frame version skips only the entity update; lists are still invalidated and refetched', async () => {
    await setup();
    const detail = vi.fn(() => row('T-1', 2));
    const list = vi.fn(() => ({ items: [] as Row[] }));
    observe(entityKey('tasks', 'T-1'), detail);
    observe(listKey('tasks', 'tasks', { filter: 'v2' }), list);
    await advance(1000);
    detail.mockClear();
    list.mockClear();
    const subs = [server.subId('entity:T-1') ?? ''];
    server.emit(changeFrame({ ref: 'T-1', subs, version: 2 }));
    expect(qc.getQueryState(listKey('tasks', 'tasks', { filter: 'v2' }))?.isInvalidated).toBe(true);
    await advance(250);
    expect(list).toHaveBeenCalledTimes(1);
    expect(detail).not.toHaveBeenCalled();
  });

  it('PF-07: a threads change refetches the counts once and never needs the open list', async () => {
    await setup();
    const counts = vi.fn(() => ({ open: 1, finished: 0, running: 1 }));
    observe(auxKey('threads', 'counts'), counts);
    await advance(1000);
    counts.mockClear();
    expect(subTopics()).toEqual(['collection:threads']);
    const subs = [server.subId('collection:threads') ?? ''];
    server.emit(changeFrame({ ref: 'TH-1', subs, version: 2 }));
    server.emit(changeFrame({ ref: 'TH-2', subs, version: 2 }));
    expect(qc.getQueryState(auxKey('threads', 'counts'))?.isInvalidated).toBe(true);
    await advance(250);
    expect(counts).toHaveBeenCalledTimes(1);
  });

  it('a campaigns change refetches the calendar and the portfolio with no campaign subscription', async () => {
    await setup();
    const calendar = vi.fn(() => ({ items: [] }));
    const portfolio = vi.fn(() => ({ rows: [] }));
    observe(auxKey('campaigns', 'calendar', { from: '2026-10-01', to: '2026-12-31' }), calendar);
    observe(auxKey('campaigns', 'portfolio', {}), portfolio);
    await advance(1000);
    calendar.mockClear();
    portfolio.mockClear();
    expect(subTopics()).toEqual(['collection:campaigns']);
    const subs = [server.subId('collection:campaigns') ?? ''];
    server.emit(changeFrame({ ref: 'MC-1', subs, version: 2 }));
    await advance(250);
    expect(calendar).toHaveBeenCalledTimes(1);
    expect(portfolio).toHaveBeenCalledTimes(1);
  });

  it('hands inline data to writeEntity and writes nothing itself', async () => {
    const writeEntity = vi.fn();
    await setup({ writeEntity });
    observe(entityKey('tasks', 'T-1'), () => row('T-1', 1));
    observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1)] }));
    await advance(1000);
    const subs = server.subIds('entity:T-1', 'collection:tasks');
    server.emit(changeFrame({ ref: 'T-1', subs, version: 2, data: row('T-1', 2, 'New') }));
    expect(writeEntity).toHaveBeenCalledWith('T-1', row('T-1', 2, 'New'), {
      module: 'tasks',
      collection: 'tasks',
      version: 2,
    });
    expect((qc.getQueryData(entityKey('tasks', 'T-1')) as Row).version).toBe(1);
  });

  it('without writeEntity, writes inline data to the entity and list rows only when newer', async () => {
    await setup();
    observe(entityKey('tasks', 'T-1'), () => row('T-1', 1));
    observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1), row('T-2', 1)] }));
    await advance(1000);
    const subs = server.subIds('entity:T-1', 'collection:tasks');
    server.emit(changeFrame({ ref: 'T-1', subs, version: 2, data: row('T-1', 2, 'New') }));
    expect((qc.getQueryData(entityKey('tasks', 'T-1')) as Row).title).toBe('New');
    const list = qc.getQueryData(listKey('tasks', 'tasks')) as { items: Row[] };
    expect(list.items[0]?.title).toBe('New');
    expect(list.items[1]?.title).toBe('T-2');
    server.emit(changeFrame({ ref: 'T-1', subs, version: 2, data: row('T-1', 2, 'Stale') }));
    expect((qc.getQueryData(entityKey('tasks', 'T-1')) as Row).title).toBe('New');
  });

  describe('a view of the ref that has no version', () => {
    const view = (name: string) => ({ ref: 'D-7', name });
    /** The CRM's row of `D-7` at version 7, and beside it another module's view of the same ref. */
    async function both(options: AttachOptions = {}) {
      await setup(options);
      const copy = vi.fn(() => row('D-7', 7));
      const other = vi.fn(() => view('as the server puts it together'));
      observe(entityKey('crm', 'D-7'), copy);
      observe(entityKey('shell', 'D-7'), other);
      await advance(1000);
      copy.mockClear();
      other.mockClear();
      const emit = async (over: Partial<Parameters<typeof changeFrame>[0]>) => {
        const subs = [server.subId('entity:D-7') ?? ''];
        server.emit(changeFrame({ ref: 'D-7', subs, ...over }));
        await advance(1000);
      };
      return { copy, other, emit };
    }

    it('is read at every frame; a copy of the row skips the version it has', async () => {
      const { copy, other, emit } = await both();
      await emit({ version: 7 });
      expect(other).toHaveBeenCalledTimes(1);
      expect(copy).not.toHaveBeenCalled();
      await emit({ version: 8 });
      expect(other).toHaveBeenCalledTimes(2);
      expect(copy).toHaveBeenCalledTimes(1);
    });

    it('is read, never written, when the frame carries the row', async () => {
      const { copy, other, emit } = await both();
      await emit({ version: 8, data: row('D-7', 8, 'New') });
      expect(other).toHaveBeenCalledTimes(1);
      expect(qc.getQueryData(entityKey('shell', 'D-7'))).toEqual(
        view('as the server puts it together'),
      );
      expect(copy).not.toHaveBeenCalled();
      expect(qc.getQueryData<Row>(entityKey('crm', 'D-7'))?.title).toBe('New');
    });

    it('is read when the ledger takes the row of the frame', async () => {
      const writeEntity = vi.fn();
      const { copy, other, emit } = await both({ writeEntity });
      await emit({ version: 8, data: row('D-7', 8, 'New') });
      expect(writeEntity).toHaveBeenCalledTimes(1);
      expect(other).toHaveBeenCalledTimes(1);
      expect(copy).not.toHaveBeenCalled();
    });

    it('is read on an own echo: the write knew only the copies of the row', async () => {
      const { copy, other, emit } = await both({
        pending: { isPendingOrRecent: (k) => k === 'KEY-1', hasPending: () => false },
      });
      await emit({ version: 8, client_key: 'KEY-1' });
      expect(other).toHaveBeenCalledTimes(1);
      expect(copy).not.toHaveBeenCalled();
    });
  });

  it('reads the copy that is behind, not the one that has the version', async () => {
    await setup();
    const ahead = vi.fn(() => row('D-7', 8));
    const behind = vi.fn(() => row('D-7', 7));
    observe(entityKey('crm', 'D-7'), ahead);
    observe(entityKey('revenue', 'D-7'), behind);
    await advance(1000);
    ahead.mockClear();
    behind.mockClear();
    const subs = [server.subId('entity:D-7') ?? ''];
    server.emit(changeFrame({ ref: 'D-7', subs, version: 8 }));
    await advance(1000);
    expect(behind).toHaveBeenCalledTimes(1);
    expect(ahead).not.toHaveBeenCalled();
  });

  it('invalidates list queries debounced 250 ms: five frames, one refetch', async () => {
    await setup();
    const fn = vi.fn(() => ({ items: [] }));
    observe(listKey('tasks', 'tasks'), fn);
    await advance(1000);
    fn.mockClear();
    const sub = server.subId('collection:tasks') ?? '';
    for (let i = 0; i < 5; i += 1) {
      server.emit(changeFrame({ ref: `T-${String(i)}`, subs: [sub], version: 1, op: 'created' }));
      await advance(40);
    }
    expect(fn).not.toHaveBeenCalled();
    await advance(250);
    expect(fn).toHaveBeenCalledTimes(1);
  });

  it.each(['deleted', 'archived', 'merged'] as const)(
    '%s removes the ref from lists, resets an observed entity and calls evictEntity',
    async (op) => {
      const evictEntity = vi.fn();
      await setup({ evictEntity });
      const entityFn = vi.fn(() => row('T-1', 1));
      observe(entityKey('tasks', 'T-1'), entityFn);
      observe(entityKey('tasks', 'T-2'), () => row('T-2', 1), false); // observed but disabled
      qc.setQueryData(entityKey('tasks', 'T-3'), row('T-3', 1)); // unobserved
      observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1), row('T-3', 1)] }));
      await advance(1000);
      const sub = server.subId('entity:T-1') ?? '';
      const listSub = server.subId('collection:tasks') ?? '';
      server.emit(changeFrame({ ref: 'T-1', subs: [sub, listSub], op, version: 5 }));
      expect(evictEntity).toHaveBeenCalledWith('T-1');
      const list = qc.getQueryData(listKey('tasks', 'tasks')) as { items: Row[] };
      expect(list.items.map((r) => r.ref)).toEqual(['T-3']);
      server.emit(changeFrame({ ref: 'T-3', subs: [listSub], op, version: 5 }));
      expect(qc.getQueryCache().find({ queryKey: entityKey('tasks', 'T-3') })).toBeUndefined();
      await advance(0);
    },
  );
});

describe('list invalidation marks stale at once (round 5)', () => {
  it('flags the lists invalidated synchronously and refetches once per list after 250 ms', async () => {
    const viaOption = vi.fn();
    let real: QueryClient['invalidateQueries'] = () => Promise.resolve();
    await setup({
      invalidate: (f) => {
        viaOption(f);
        return real(f);
      },
    });
    real = qc.invalidateQueries.bind(qc);
    const a = vi.fn(() => ({ items: [] }));
    const b = vi.fn(() => ({ items: [] }));
    observe(listKey('tasks', 'tasks', { s: 'a' }), a);
    observe(listKey('tasks', 'tasks', { s: 'b' }), b);
    await advance(1000);
    a.mockClear();
    b.mockClear();
    const sub = server.subId('collection:tasks') ?? '';
    server.emit(changeFrame({ ref: 'T-1', subs: [sub], version: 1, op: 'created' }));
    expect(viaOption).toHaveBeenCalledWith(expect.objectContaining({ refetchType: 'none' }));
    for (const p of [{ s: 'a' }, { s: 'b' }]) {
      expect(qc.getQueryState(listKey('tasks', 'tasks', p))?.isInvalidated).toBe(true);
    }
    expect(a).not.toHaveBeenCalled();
    for (let i = 2; i < 6; i += 1) {
      await advance(40);
      server.emit(changeFrame({ ref: `T-${String(i)}`, subs: [sub], version: 1, op: 'created' }));
    }
    expect(a).not.toHaveBeenCalled();
    await advance(250);
    expect(a).toHaveBeenCalledTimes(1);
    expect(b).toHaveBeenCalledTimes(1);
    expect(
      viaOption.mock.calls.some(([f]) => (f as { refetchType?: string }).refetchType !== 'none'),
    ).toBe(true);
  });

  it('works without the option too', async () => {
    await setup();
    const a = vi.fn(() => ({ items: [] }));
    observe(listKey('tasks', 'tasks'), a);
    await advance(1000);
    a.mockClear();
    server.emit(
      changeFrame({
        ref: 'T-1',
        subs: [server.subId('collection:tasks') ?? ''],
        version: 1,
        op: 'created',
      }),
    );
    expect(qc.getQueryState(listKey('tasks', 'tasks'))?.isInvalidated).toBe(true);
    expect(a).not.toHaveBeenCalled();
    await advance(250);
    expect(a).toHaveBeenCalledTimes(1);
  });
});

describe('notify frames', () => {
  it.each([
    { name: 'list', key: listKey('shell', 'proposals', { state: 'pending', reviewer: 'me' }) },
    { name: 'aux detail', key: auxKey('shell', 'proposal', { key: 'PC-88' }) },
  ])('@SHL-FR-60 maps the proposal $name to user:me', async ({ key }) => {
    await setup();
    expect(defaultTopicsFor(key)).toEqual(['user:me']);
  });

  it.each([
    ['review.proposal.applied', [1, 1, 1, 1, 1, 0, 0, 0]],
    ['inbox.item.created', [0, 0, 0, 1, 1, 0, 0, 0]],
  ])('@SHL-FR-60 invalidates only the queries affected by %s', async (kind, calls) => {
    await setup();
    const keys = [
      listKey('shell', 'proposals', { state: 'pending' }),
      listKey('shell', 'proposals', { state: 'applied' }),
      auxKey('shell', 'proposal', { key: 'PC-88' }),
      auxKey('shell', 'inbox'),
      listKey('shell', 'inbox', { tab: 'all' }),
      listKey('crm', 'companies'),
      listKey('shell', 'activity', {}),
      auxKey('crm', 'proposal', { key: 'PC-88' }),
    ];
    const fetches = keys.map((key) => {
      const fetch = vi.fn(() => ({ items: [] }));
      observe(key, fetch);
      return fetch;
    });
    const inactive = [
      listKey('shell', 'proposals', { state: 'failed' }),
      auxKey('shell', 'proposal', { key: 'PC-89' }),
    ];
    await advance(1000); // covered; what is cached from here on is newer than that
    for (const key of inactive) qc.setQueryData(key, { items: [] });
    for (const fetch of fetches) fetch.mockClear();
    server.emit(notifyFrame({ sub: server.subId('user:me') ?? '', kind }));
    await advance(100);
    expect(fetches.map((fetch) => fetch.mock.calls.length)).toEqual(calls);
    for (const key of inactive)
      expect(qc.getQueryState(key)?.isInvalidated).toBe(kind.startsWith('review.proposal.'));
  });

  it('@SHL-FR-60 re-syncs proposal lists and details on the second welcome', async () => {
    await setup();
    const keys = [
      listKey('shell', 'proposals', { reviewer: 'me' }),
      auxKey('shell', 'proposal', { key: 'PC-88' }),
      auxKey('shell', 'inbox'),
      listKey('crm', 'companies'),
    ];
    const fetches = keys.map((key) => {
      const fetch = vi.fn(() => ({ items: [] }));
      observe(key, fetch);
      return fetch;
    });
    const inactive = auxKey('shell', 'proposal', { key: 'PC-89' });
    qc.setQueryData(inactive, { key: 'PC-89' });
    await advance(1000);
    for (const fetch of fetches) fetch.mockClear();
    server.close(1012);
    await advance(TIMING.backoffMax);
    expect(server.framesOf('hello')).toHaveLength(2);
    expect(fetches.map((fetch) => fetch.mock.calls.length)).toEqual([1, 1, 1, 0]);
    expect(qc.getQueryState(inactive)?.isInvalidated).toBe(true);
  });

  it('maps comments pages only when subject is a string', () => {
    expect(defaultTopicsFor(listKey('shell', 'comments', { subject: 'T-1', after: null }))).toEqual(
      ['activity:T-1'],
    );
    expect(
      defaultTopicsFor(listKey('shell', 'comments', { subject: 'T-1', after: 'page-2' })),
    ).toEqual(['activity:T-1']);
    for (const params of [undefined, null, {}, { subject: 1 }, { subject: null }]) {
      expect(defaultTopicsFor(listKey('shell', 'comments', params))).toEqual([]);
    }
  });

  it('@SHL-FR-32 invalidates every comments page of the notified subject and its activity lists only', async () => {
    await setup();
    const keys = [
      listKey('shell', 'comments', { subject: 'T-1', after: null }),
      listKey('shell', 'comments', { subject: 'T-1', after: 'page-2' }),
      listKey('shell', 'comments', { subject: 'T-2', after: null }),
      listKey('shell', 'comments', {}),
      listKey('shell', 'comments', { subject: 'home', after: null }),
      listKey('shell', 'activity', { ref: 'T-1' }),
      listKey('shell', 'activity', {}),
    ];
    const fetches = keys.map((key) => {
      const fetch = vi.fn(() => ({ items: [] }));
      observe(key, fetch);
      return fetch;
    });
    // Unobserved pages are marked stale by the same invalidation path.
    const inactive = listKey('shell', 'comments', { subject: 'T-1', after: 'page-3' });
    qc.setQueryData(inactive, { items: [] });
    await advance(1000);
    for (const fetch of fetches) fetch.mockClear();
    server.emit(
      notifyFrame({
        sub: server.subId('activity:T-1') ?? '',
        kind: 'comments.comment.created',
        id: 'comment-1',
      }),
    );
    await advance(100);
    expect(fetches.map((fetch) => fetch.mock.calls.length)).toEqual([1, 1, 0, 0, 0, 1, 0]);
    expect(qc.getQueryState(inactive)?.isInvalidated).toBe(true);
    for (const fetch of fetches) fetch.mockClear();
    server.emit(
      notifyFrame({ sub: server.subId('activity:home') ?? '', kind: 'activity.entry.created' }),
    );
    await advance(100);
    expect(fetches.map((fetch) => fetch.mock.calls.length)).toEqual([0, 0, 0, 0, 0, 0, 1]);
  });

  it('invalidates inbox keys on user:me and activity feeds on activity:*, never writing the payload', async () => {
    const onGrantChanged = vi.fn();
    await setup({ onGrantChanged });
    const inbox = vi.fn(() => ({ items: [] }));
    const counters = vi.fn(() => ({ n: 1 }));
    const home = vi.fn(() => ({ items: [] }));
    const entityFeed = vi.fn(() => ({ items: [] }));
    const other = vi.fn(() => ({ items: [] }));
    observe(listKey('shell', 'inbox'), inbox);
    observe(auxKey('shell', 'inbox'), counters);
    observe(listKey('shell', 'activity', {}), home);
    observe(listKey('shell', 'activity', { ref: 'T-1' }), entityFeed);
    observe(listKey('shell', 'sessions'), other);
    await advance(1000);
    for (const f of [inbox, counters, home, entityFeed, other]) f.mockClear();
    const me = server.subId('user:me') ?? '';
    server.emit(notifyFrame({ sub: me, kind: 'inbox.item.created', id: 'x' }));
    await advance(100);
    expect(inbox).toHaveBeenCalledTimes(1);
    expect(counters).toHaveBeenCalledTimes(1);
    expect(home).not.toHaveBeenCalled();
    server.emit(
      notifyFrame({ sub: server.subId('activity:home') ?? '', kind: 'activity.entry.created' }),
    );
    await advance(100);
    expect(home).toHaveBeenCalledTimes(1);
    expect(entityFeed).not.toHaveBeenCalled();
    server.emit(
      notifyFrame({ sub: server.subId('activity:T-1') ?? '', kind: 'comments.comment.created' }),
    );
    await advance(100);
    expect(entityFeed).toHaveBeenCalledTimes(1);
    expect(other).not.toHaveBeenCalled();
    server.emit(notifyFrame({ sub: me, kind: 'identity.grant.changed' }));
    expect(onGrantChanged).toHaveBeenCalledTimes(1);
  });
});

describe('resync, forbidden and quarantine', () => {
  async function seeded(options: AttachOptions = {}) {
    await setup(options);
    const entityFn = vi.fn(() => row('T-1', 1));
    const entity = observe(entityKey('tasks', 'T-1'), entityFn);
    const otherFn = vi.fn(() => row('T-2', 1));
    observe(entityKey('tasks', 'T-2'), otherFn);
    const listFn = vi.fn(() => ({ items: [row('T-1', 1), row('T-2', 1)] }));
    observe(listKey('tasks', 'tasks'), listFn);
    const outsider = vi.fn(() => ({ n: 1 }));
    observe(['analytics', 'q', {}], outsider); // not realtime-mapped
    qc.setQueryData(entityKey('tasks', 'T-5'), row('T-5', 1)); // unobserved
    await advance(1000);
    for (const f of [entityFn, otherFn, listFn, outsider]) f.mockClear();
    return { entity, entityFn, otherFn, listFn, outsider };
  }

  it('resync with subs and a non-ACL reason invalidates only those queries and calls onResync', async () => {
    const onResync = vi.fn();
    const quarantine = vi.fn();
    const { entityFn, otherFn, outsider } = await seeded({ onResync, quarantine });
    server.emit(
      resyncFrame({ subs: [server.subId('entity:T-1') ?? ''], reason: 'resume_too_old' }),
    );
    await advance(100);
    expect(entityFn).toHaveBeenCalledTimes(1);
    expect(otherFn).not.toHaveBeenCalled();
    expect(outsider).not.toHaveBeenCalled();
    expect(onResync).toHaveBeenCalledWith([entityKey('tasks', 'T-1')]);
    expect(quarantine).not.toHaveBeenCalled();
  });

  it('unscoped resync covers every query in the cache, non-realtime ones included', async () => {
    const onResync = vi.fn();
    const { entityFn, otherFn, listFn, outsider } = await seeded({ onResync });
    server.emit({ t: 'resync', reason: 'resume_too_old' });
    await advance(100);
    for (const f of [entityFn, otherFn, listFn, outsider]) expect(f).toHaveBeenCalledTimes(1);
    const keys = onResync.mock.calls[0]?.[0] as QueryKey[];
    expect(keys).toHaveLength(5);
  });

  describe('reconciliation reasons of KR8 (D9, D10)', () => {
    /** A write ledger double: `quarantine` purges the pending writes of the refs it is given. */
    function ledger() {
      const pendingWrites = new Map<string, string>([
        ['T-1', 'edit title of T-1'],
        ['T-9', 'edit title of T-9'],
      ]);
      const quarantine = vi.fn((info: { keys: QueryKey[]; refs: string[] }) => {
        for (const ref of info.refs) pendingWrites.delete(ref);
      });
      return { pendingWrites, quarantine };
    }

    it('an unscoped resync graph_changed only invalidates: no quarantine, a pending write on another entity survives', async () => {
      const { pendingWrites, quarantine } = ledger();
      const { entityFn, otherFn, listFn } = await seeded({ quarantine });
      server.emit({ t: 'resync', reason: 'graph_changed' });
      await advance(100);
      expect(quarantine).not.toHaveBeenCalled();
      for (const f of [entityFn, otherFn, listFn]) expect(f).toHaveBeenCalledTimes(1);
      expect([...pendingWrites.keys()].sort()).toEqual(['T-1', 'T-9']);
      expect(qc.getQueryData(entityKey('tasks', 'T-1'))).toBeDefined();
    });

    it('a scoped resync notify_lost invalidates the named subscriptions and never quarantines', async () => {
      const { pendingWrites, quarantine } = ledger();
      await setup({ quarantine });
      const inboxFn = vi.fn(() => ({ items: [] }));
      observe(listKey('shell', 'inbox'), inboxFn);
      const entityFn = vi.fn(() => row('T-1', 1));
      observe(entityKey('tasks', 'T-1'), entityFn);
      await advance(1000);
      inboxFn.mockClear();
      entityFn.mockClear();
      server.emit(resyncFrame({ subs: server.subIds('user:me'), reason: 'notify_lost' }));
      await advance(100);
      expect(inboxFn).toHaveBeenCalledTimes(1);
      expect(entityFn).not.toHaveBeenCalled();
      expect(quarantine).not.toHaveBeenCalled();
      expect([...pendingWrites.keys()].sort()).toEqual(['T-1', 'T-9']);
    });

    it('resync acl_changed naming one entity subscription quarantines only that entity', async () => {
      const { pendingWrites, quarantine } = ledger();
      const { otherFn } = await seeded({ quarantine });
      server.emit(resyncFrame({ subs: [server.subId('entity:T-1') ?? ''], reason: 'acl_changed' }));
      await advance(100);
      expect(quarantine).toHaveBeenCalledTimes(1);
      expect(quarantine).toHaveBeenCalledWith({ keys: [entityKey('tasks', 'T-1')], refs: ['T-1'] });
      expect([...pendingWrites.keys()]).toEqual(['T-9']); // the unrelated pending write survives
      expect(otherFn).not.toHaveBeenCalled();
      expect(qc.getQueryData(entityKey('tasks', 'T-2'))).toBeDefined();
    });
  });

  it('resync acl_changed quarantines: hook first, observed data cleared at once, refs out of lists, a failing refetch leaves nothing', async () => {
    const calls: string[] = [];
    const quarantine = vi.fn(() => {
      calls.push('hook');
      expect(qc.getQueryData(entityKey('tasks', 'T-1'))).toBeDefined(); // hook runs before removal
    });
    const { entityFn, otherFn } = await seeded({ quarantine });
    entityFn.mockImplementation(() => {
      throw new Error('403');
    });
    server.emit(resyncFrame({ subs: [server.subId('entity:T-1') ?? ''], reason: 'acl_changed' }));
    expect(calls).toEqual(['hook']);
    expect(quarantine).toHaveBeenCalledWith({ keys: [entityKey('tasks', 'T-1')], refs: ['T-1'] });
    expect(qc.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    const list = qc.getQueryData(listKey('tasks', 'tasks')) as { items: Row[] };
    expect(list.items.map((r) => r.ref)).toEqual(['T-2']);
    await advance(1000);
    expect(qc.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    expect(qc.getQueryState(entityKey('tasks', 'T-1'))?.status).toBe('error');
    expect(otherFn).not.toHaveBeenCalled();
  });

  it('quarantine removes unobserved queries and cancels in-flight reads of the collection', async () => {
    await seeded();
    let resolveStale: (v: unknown) => void = () => undefined;
    const stale = new Promise((r) => {
      resolveStale = r;
    });
    // an in-flight list read of the same collection, started before the revocation
    const inflight = observe(listKey('tasks', 'tasks', { page: 2 }), () => stale);
    await advance(0);
    expect(qc.getQueryState(listKey('tasks', 'tasks', { page: 2 }))?.fetchStatus).toBe('fetching');
    const entitySub = server.subId('entity:T-5');
    expect(entitySub).toBeUndefined();
    server.emit(resyncFrame({ subs: [server.subId('entity:T-1') ?? ''], reason: 'acl_changed' }));
    await advance(0);
    resolveStale({ items: [row('T-1', 7, 'revoked')] });
    await advance(100);
    const data = qc.getQueryData(listKey('tasks', 'tasks', { page: 2 }));
    expect(JSON.stringify(data ?? null)).not.toContain('revoked');
    inflight.unsubscribe();
  });

  it('quarantine removes unobserved entity queries', async () => {
    await setup();
    qc.setQueryData(entityKey('tasks', 'T-5'), row('T-5', 1));
    const held = attachment.holdTopicsFor([entityKey('tasks', 'T-5')]);
    await advance(1000);
    server.emit(resyncFrame({ subs: [server.subId('entity:T-5') ?? ''], reason: 'acl_changed' }));
    expect(qc.getQueryCache().find({ queryKey: entityKey('tasks', 'T-5') })).toBeUndefined();
    held();
  });

  it('error forbidden drops the subscription, does not re-subscribe while observed, and quarantines', async () => {
    const quarantine = vi.fn();
    const { entityFn } = await seeded({ quarantine });
    entityFn.mockRejectedValue(new Error('403'));
    server.emit(errorFrame({ sub: server.subId('entity:T-1') ?? '', code: 'forbidden' }));
    expect(quarantine).toHaveBeenCalledWith({ keys: [entityKey('tasks', 'T-1')], refs: ['T-1'] });
    expect(qc.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    server.close(1012);
    await advance(TIMING.backoffMax);
    expect(server.framesOf('hello')[1]?.subs.map((s) => s.topic)).not.toContain('entity:T-1');
  });

  describe('collection revocation (B1)', () => {
    const deal = (n: number) => row(`D-${String(n)}`, 1);

    it('a list-only snapshot passes the refs of its rows to the quarantine hook', async () => {
      const quarantine = vi.fn();
      await setup({ quarantine });
      observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1), row('T-2', 1)] }));
      await advance(1000);
      server.emit(
        resyncFrame({ subs: [server.subId('collection:tasks') ?? ''], reason: 'acl_changed' }),
      );
      expect(quarantine).toHaveBeenCalledTimes(1);
      const info = quarantine.mock.calls[0]?.[0] as { keys: QueryKey[]; refs: string[] };
      expect([...info.refs].sort()).toEqual(['T-1', 'T-2']);
    });

    it('an unobserved detail of the collection is removed and its ref is passed', async () => {
      const quarantine = vi.fn();
      await setup({ quarantine });
      observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1)] }));
      qc.setQueryData(entityKey('tasks', 'T-5'), row('T-5', 1));
      qc.setQueryData(entityKey('crm', 'D-1'), deal(1));
      await advance(1000);
      server.emit(
        resyncFrame({ subs: [server.subId('collection:tasks') ?? ''], reason: 'acl_changed' }),
      );
      const info = quarantine.mock.calls[0]?.[0] as { keys: QueryKey[]; refs: string[] };
      expect(info.refs).toContain('T-5');
      expect(info.keys).toContainEqual(entityKey('tasks', 'T-5'));
      expect(qc.getQueryCache().find({ queryKey: entityKey('tasks', 'T-5') })).toBeUndefined();
      expect(qc.getQueryData(entityKey('crm', 'D-1'))).toBeDefined(); // other collection kept
    });

    it('an observed detail of the collection is reset and its ref is passed', async () => {
      const quarantine = vi.fn();
      await setup({ quarantine });
      const detailFn = vi.fn(() => row('T-3', 1));
      observe(entityKey('tasks', 'T-3'), detailFn);
      observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1)] }));
      await advance(1000);
      detailFn.mockImplementation(() => {
        throw new Error('403');
      });
      server.emit(
        resyncFrame({ subs: [server.subId('collection:tasks') ?? ''], reason: 'acl_changed' }),
      );
      const info = quarantine.mock.calls[0]?.[0] as { keys: QueryKey[]; refs: string[] };
      expect(info.refs).toContain('T-3');
      expect(qc.getQueryData(entityKey('tasks', 'T-3'))).toBeUndefined();
      expect(qc.getQueryCache().find({ queryKey: entityKey('tasks', 'T-3') })).toBeDefined();
    });

    it('an entity-scoped revocation does not touch the rest of its collection', async () => {
      const quarantine = vi.fn();
      await setup({ quarantine });
      observe(entityKey('tasks', 'T-1'), () => row('T-1', 1));
      qc.setQueryData(entityKey('tasks', 'T-5'), row('T-5', 1));
      await advance(1000);
      server.emit(resyncFrame({ subs: [server.subId('entity:T-1') ?? ''], reason: 'acl_changed' }));
      expect(quarantine).toHaveBeenCalledWith({ keys: [entityKey('tasks', 'T-1')], refs: ['T-1'] });
      expect(qc.getQueryData(entityKey('tasks', 'T-5'))).toBeDefined();
    });

    it('error forbidden on a collection subscription covers its list rows and details', async () => {
      const quarantine = vi.fn();
      await setup({ quarantine });
      observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1)] }));
      qc.setQueryData(entityKey('tasks', 'T-5'), row('T-5', 1));
      await advance(1000);
      server.emit(errorFrame({ sub: server.subId('collection:tasks') ?? '', code: 'forbidden' }));
      const info = quarantine.mock.calls[0]?.[0] as { refs: string[] };
      expect([...info.refs].sort()).toEqual(['T-1', 'T-5']);
    });

    it('an unscoped acl_changed resync covers every entity of every collection', async () => {
      const quarantine = vi.fn();
      await setup({ quarantine });
      observe(listKey('tasks', 'tasks'), () => ({ items: [row('T-1', 1)] }));
      observe(listKey('crm', 'deals'), () => ({ items: [deal(1)] }));
      qc.setQueryData(entityKey('tasks', 'T-5'), row('T-5', 1));
      await advance(1000);
      server.emit({ t: 'resync', reason: 'acl_changed' });
      const info = quarantine.mock.calls[0]?.[0] as { refs: string[] };
      expect([...info.refs].sort()).toEqual(['D-1', 'T-1', 'T-5']);
    });
  });

  it('other error codes do not quarantine', async () => {
    const quarantine = vi.fn();
    await seeded({ quarantine });
    server.emit(errorFrame({ sub: server.subId('entity:T-1') ?? '', code: 'bad_topic' }));
    expect(quarantine).not.toHaveBeenCalled();
  });
});

describe('coverage and replay (D12, D26)', () => {
  it('first welcome without resume invalidates queries fetched before it; a resumed one does not', async () => {
    // not resumed: the hello's welcome confirms the topics without replay
    server = createMockRealtimeServer({ autoWelcome: false });
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client = new RealtimeClient({
      url: 'ws://x/',
      client: 'web/test',
      WebSocket: server.WebSocket,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    attachment = attachToQueryClient(qc, client, registry);
    const fn = vi.fn(() => row('T-1', 1));
    observe(entityKey('tasks', 'T-1'), fn);
    await advance(100); // fetched before the socket exists
    expect(fn).toHaveBeenCalledTimes(1);
    client.connect();
    await advance(1000);
    server.emit({
      t: 'welcome',
      session: 's',
      server_version: 'a',
      min_client_version: 'a',
      feed_seq: 5,
    });
    await advance(100);
    expect(fn).toHaveBeenCalledTimes(2);
    attachment.detach();
    qc.clear();

    // resumed: nothing to invalidate
    server = createMockRealtimeServer({ autoWelcome: false });
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client = new RealtimeClient({
      url: 'ws://x/',
      client: 'web/test',
      WebSocket: server.WebSocket,
      resumeFeedSeq: 3,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    attachment = attachToQueryClient(qc, client, registry);
    const fn2 = vi.fn(() => row('T-1', 1));
    observe(entityKey('tasks', 'T-1'), fn2);
    await advance(100);
    client.connect();
    await advance(1000);
    server.emit({
      t: 'welcome',
      session: 's',
      server_version: 'a',
      min_client_version: 'a',
      feed_seq: 5,
    });
    await advance(100);
    expect(fn2).toHaveBeenCalledTimes(1);
  });

  it('a restored-query hold in a resumed hello is not invalidated; a later sub after an unsub is', async () => {
    server = createMockRealtimeServer();
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client = new RealtimeClient({
      url: 'ws://x/',
      client: 'web/test',
      WebSocket: server.WebSocket,
      resumeFeedSeq: 3,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    attachment = attachToQueryClient(qc, client, registry);
    const fn = vi.fn(() => row('T-1', 2));
    qc.setQueryData(entityKey('tasks', 'T-1'), row('T-1', 1));
    const release = attachment.holdTopicsFor([entityKey('tasks', 'T-1')]);
    const o = observe(entityKey('tasks', 'T-1'), fn, true, Infinity);
    client.connect();
    await advance(1000);
    expect(fn).not.toHaveBeenCalled(); // welcome covered it with replay
    o.unsubscribe();
    release();
    await advance(31_000);
    const again = observe(entityKey('tasks', 'T-1'), fn, true, Infinity);
    await advance(1000);
    // new sub, covered by a pong: the cached copy is older than the coverage
    expect(fn).toHaveBeenCalledTimes(1);
    again.unsubscribe();
  });

  it('a GET that completed while its sub waited in the outbound queue is refetched once when covered', async () => {
    await setup();
    for (let i = 0; i < 20; i += 1) client.subscribe(`entity:fill-${String(i)}`);
    const fn = vi.fn(() => row('T-1', 1));
    observe(entityKey('tasks', 'T-1'), fn);
    await advance(10);
    expect(fn).toHaveBeenCalledTimes(1);
    expect(client.isCovered('entity:T-1')).toBe(false);
    await advance(5000);
    expect(client.isCovered('entity:T-1')).toBe(true);
    expect(fn).toHaveBeenCalledTimes(2);
    await advance(60_000);
    expect(fn).toHaveBeenCalledTimes(2);
  });

  it('a GET answered in the same millisecond as the coverage is refetched too', async () => {
    server = createMockRealtimeServer();
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client = new RealtimeClient({
      url: 'ws://x/',
      client: 'web/test',
      WebSocket: server.WebSocket,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    attachment = attachToQueryClient(qc, client, registry);
    const key = entityKey('tasks', 'T-1');
    const fn = vi.fn(() => row('T-1', 1));
    observe(key, fn);
    await advance(0); // the clock stands still: answered first, covered after
    expect(qc.getQueryState(key)?.dataUpdatedAt).toBe(Date.now());
    expect(client.isCovered('entity:T-1')).toBe(false);
    client.connect();
    await advance(0);
    expect(client.isCovered('entity:T-1')).toBe(true);
    expect(fn).toHaveBeenCalledTimes(2);
  });

  function trackInvalidations(key: QueryKey): () => number {
    let n = 0;
    qc.getQueryCache().subscribe((e) => {
      if (
        e.type === 'updated' &&
        e.action.type === 'invalidate' &&
        JSON.stringify(e.query.queryKey) === JSON.stringify(key)
      )
        n += 1;
    });
    return () => n;
  }

  it('an in-flight initial fetch spanning coverage gets an invalidate action', async () => {
    await setup();
    const key = entityKey('tasks', 'T-1');
    const count = trackInvalidations(key);
    const pending: ((v: Row) => void)[] = [];
    server.autoPong = false;
    observe(key, () => new Promise<Row>((r) => pending.push(r)));
    await advance(10);
    expect(qc.getQueryState(key)?.fetchStatus).toBe('fetching');
    expect(count()).toBe(0);
    server.emit({ t: 'pong' });
    await advance(0);
    expect(count()).toBe(1);
  });

  it('a change during an initial fetch with no data also dispatches invalidate', async () => {
    await setup();
    client.subscribe('entity:T-1'); // already covered
    await advance(10);
    expect(client.isCovered('entity:T-1')).toBe(true);
    const key = entityKey('tasks', 'T-1');
    const count = trackInvalidations(key);
    observe(key, () => new Promise<Row>(() => undefined));
    await advance(10);
    expect(count()).toBe(0);
    server.emit(changeFrame({ ref: 'T-1', subs: [server.subId('entity:T-1') ?? ''], version: 2 }));
    await advance(0);
    expect(count()).toBe(1);
    server.emit(changeFrame({ ref: 'T-1', subs: [server.subId('entity:T-1') ?? ''], version: 3 }));
    await advance(0);
    expect(count()).toBe(2);
  });
});

describe('fallback polling', () => {
  it('@SHL-FR-60 polls only observed proposal aux queries, leaving Inbox counts alone', async () => {
    await setup();
    const proposal = vi.fn(() => ({ key: 'PC-88' }));
    const inbox = vi.fn(() => ({ review: 1 }));
    const other = vi.fn(() => ({ n: 1 }));
    observe(auxKey('shell', 'proposal', { key: 'PC-88' }), proposal);
    observe(auxKey('shell', 'inbox'), inbox);
    observe(auxKey('shell', 'links', 'T-1'), other);
    const inactive = auxKey('shell', 'proposal', { key: 'PC-89' });
    await advance(1000); // covered; what is cached from here on is newer than that
    qc.setQueryData(inactive, { key: 'PC-89' });
    server.refuse();
    server.close(1006);
    await advance(TIMING.fallback + 100);
    expect(client.getState().status).toBe('fallback');
    for (const fetch of [proposal, inbox, other]) fetch.mockClear();
    await advance(29_000);
    expect(proposal).not.toHaveBeenCalled();
    await advance(1000);
    expect(proposal).toHaveBeenCalledTimes(1);
    expect(inbox).not.toHaveBeenCalled();
    expect(other).not.toHaveBeenCalled();
    expect(qc.getQueryState(inactive)?.isInvalidated).toBe(false);
  });

  it('refetches active mapped queries every 30 s while in fallback only', async () => {
    server = createMockRealtimeServer();
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client = new RealtimeClient({
      url: 'ws://x/',
      client: 'web/test',
      WebSocket: server.WebSocket,
      random: () => 0.5,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    attachment = attachToQueryClient(qc, client, registry);
    const entityFn = vi.fn(() => row('T-1', 1));
    const outsider = vi.fn(() => 1);
    observe(entityKey('tasks', 'T-1'), entityFn);
    observe(['analytics', 'q', {}], outsider);
    server.refuse();
    client.connect();
    await advance(TIMING.fallback + 100);
    expect(client.getState().status).toBe('fallback');
    entityFn.mockClear();
    await advance(30_000);
    expect(entityFn).toHaveBeenCalledTimes(1);
    await advance(30_000);
    expect(entityFn).toHaveBeenCalledTimes(2);
    expect(outsider).toHaveBeenCalledTimes(1);
    server.accept();
    await advance(TIMING.backoffMax);
    expect(client.getState().status).toBe('open');
    entityFn.mockClear();
    await advance(120_000);
    // open again: only the coverage invalidation, no polling
    expect(entityFn.mock.calls.length).toBeLessThanOrEqual(1);
  });
});

describe('the invalidate option (round 4)', () => {
  let real: QueryClient['invalidateQueries'];
  const viaOption = vi.fn((filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
    real(filters),
  );
  let direct: ReturnType<typeof vi.spyOn>;

  async function setupWithOption(extra: AttachOptions = {}) {
    viaOption.mockClear();
    await setup({ invalidate: (f) => viaOption(f), ...extra });
    real = qc.invalidateQueries.bind(qc);
    direct = vi.spyOn(qc, 'invalidateQueries');
  }

  it('every invalidation path goes through it, never through queryClient directly', async () => {
    await setupWithOption({
      pending: { isPendingOrRecent: () => false, hasPending: (r) => r === 'T-9' },
    });
    observe(entityKey('tasks', 'T-1'), () => row('T-1', 1));
    observe(listKey('tasks', 'tasks'), () => ({ items: [] }));
    observe(auxKey('shell', 'links', 'M-41'), () => []);
    observe(listKey('shell', 'inbox'), () => ({ items: [] }));
    observe(entityKey('tasks', 'T-2'), () => row('T-2', 1));
    await advance(1000);
    const count = () => viaOption.mock.calls.length;
    let before = count();
    server.emit(changeFrame({ ref: 'T-1', subs: server.subIds('entity:T-1'), version: 5 }));
    expect(count()).toBeGreaterThan(before); // entity
    await advance(300);
    before = count();
    server.emit(changeFrame({ ref: 'T-3', subs: server.subIds('collection:tasks'), version: 1 }));
    await advance(300);
    expect(count()).toBeGreaterThan(before); // debounced list
    before = count();
    server.emit(
      linkChangeFrame({
        ref: 'L-1',
        subs: server.subIds('links:M-41'),
        event_type: 'graph.link.created',
      }),
    );
    expect(count()).toBeGreaterThan(before); // links
    before = count();
    server.emit(
      notifyFrame({ sub: server.subIds('user:me')[0] ?? '', kind: 'inbox.item.created' }),
    );
    expect(count()).toBeGreaterThan(before); // notify
    before = count();
    server.emit(resyncFrame({ subs: server.subIds('entity:T-2'), reason: 'resume_too_old' }));
    expect(count()).toBeGreaterThan(before); // non-ACL resync
    before = count();
    client.subscribe('entity:T-new');
    observe(entityKey('tasks', 'T-new'), () => row('T-new', 1));
    await advance(3000);
    expect(count()).toBeGreaterThan(before); // coverage
    before = count();
    server.emit(changeFrame({ ref: 'T-9', subs: server.subIds('collection:tasks'), version: 2 }));
    attachment.settled('T-9');
    await advance(300);
    expect(count()).toBeGreaterThan(before); // settled
    expect(direct).not.toHaveBeenCalled();
  });

  it('fallback polling goes through it too', async () => {
    server = createMockRealtimeServer();
    qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    real = qc.invalidateQueries.bind(qc);
    direct = vi.spyOn(qc, 'invalidateQueries');
    viaOption.mockClear();
    client = new RealtimeClient({
      url: 'ws://x/',
      client: 'web/test',
      WebSocket: server.WebSocket,
      random: () => 0.5,
      onlineTarget: new EventTarget(),
      visibilityTarget: new EventTarget(),
    });
    attachment = attachToQueryClient(qc, client, registry, { invalidate: (f) => viaOption(f) });
    observe(entityKey('tasks', 'T-1'), () => row('T-1', 1));
    server.refuse();
    client.connect();
    await advance(TIMING.fallback + 100);
    viaOption.mockClear();
    await advance(30_000);
    expect(viaOption).toHaveBeenCalledTimes(1);
    expect(direct).not.toHaveBeenCalled();
  });
});

describe('reconnect and replay (round 4)', () => {
  it('a topic whose sub was queued at the drop is reconciled on the resumed welcome', async () => {
    const viaOption = vi.fn();
    let real: QueryClient['invalidateQueries'] = () => Promise.resolve();
    await setup({
      invalidate: (f) => {
        viaOption(f);
        return real(f);
      },
    });
    real = qc.invalidateQueries.bind(qc);
    const subscribed: (() => void)[] = [];
    for (let i = 0; i < 20; i += 1) subscribed.push(client.subscribe(`entity:fill-${String(i)}`));
    const fn = vi.fn(() => row('T-1', 1));
    observe(entityKey('tasks', 'T-1'), fn);
    await advance(10);
    expect(fn).toHaveBeenCalledTimes(1); // GET returned v1 while the sub waits in the queue
    expect(server.subId('entity:T-1')).toBeUndefined();
    // another subscribed topic advances the cursor (T-1's own change never reaches us)
    server.emit(
      changeFrame({ ref: 'T-99', subs: [server.subId('entity:fill-0') ?? ''], feed_seq: 102 }),
    );
    expect(client.feedSeq).toBe(102);
    viaOption.mockClear();
    server.close(1006);
    await advance(TIMING.backoffMax);
    const hello = server.framesOf('hello')[1];
    expect(hello).toMatchObject({ resume: { feed_seq: 102 } });
    expect(hello?.subs.map((s) => s.topic)).toContain('entity:T-1');
    expect(viaOption).toHaveBeenCalled();
    expect(fn).toHaveBeenCalledTimes(2);
  });

  it('a reconnect invalidates user:me and activity queries, resumed or not, but not entities', async () => {
    await setup();
    const inbox = vi.fn(() => ({ n: 1 }));
    const feed = vi.fn(() => ({ items: [] }));
    const entity = vi.fn(() => row('T-1', 1));
    observe(auxKey('shell', 'inbox'), inbox);
    observe(listKey('shell', 'activity', {}), feed);
    observe(entityKey('tasks', 'T-1'), entity);
    await advance(1000);
    for (const f of [inbox, feed, entity]) f.mockClear();
    server.close(1012);
    await advance(TIMING.backoffMax);
    expect(inbox).toHaveBeenCalledTimes(1);
    expect(feed).toHaveBeenCalledTimes(1);
    expect(entity).not.toHaveBeenCalled();
  });
});
