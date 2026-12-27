import { entityKey, listKey } from '@wrapt/api-client/query';
import { hashKey, QueryClientProvider, useQuery } from '@tanstack/react-query';
import {
  persistQueryClientRestore,
  persistQueryClientSave,
  type PersistedClient,
} from '@tanstack/react-query-persist-client';
import { renderHook, waitFor, cleanup } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { PersistKey } from '@/shell/sdk/manifest';
import {
  deferred,
  makeLayer,
  newQueryClient,
  ok,
  problem,
  task,
  type Task,
} from '@/test/data-layer';
import { setDataLayer } from './current';
import { authorizationContext } from './persistence-step';
import {
  createMemoryStore,
  createPersister,
  MAX_AGE_MS,
  PERSIST_KEY,
  SAVE_INTERVAL_MS,
} from './persistence';

afterEach(() => {
  cleanup();
  setDataLayer(undefined);
});

function env(
  options: {
    keys?: PersistKey[];
    release?: string;
    store?: ReturnType<typeof createMemoryStore>;
    guest?: boolean;
    context?: string;
  } = {},
) {
  const store = options.store ?? createMemoryStore();
  const flags = { guest: options.guest === true };
  const keys = options.keys ?? ['tasks.entity', 'tasks.list'];
  const t = makeLayer({
    persist: {
      store,
      release: options.release ?? 'r1',
      userId: 'u1',
      context: options.context ?? 'ctx-member',
      persistKeys: () => keys,
      isGuest: () => flags.guest,
    },
  });
  const p = t.layer.persistence;
  if (!p) throw new Error('persistence missing');
  const read = (n: number, o: { noStore?: boolean; version?: number; covered?: boolean } = {}) => {
    if (o.covered !== false) t.coverage.cover(`entity:T-${String(n)}`);
    return t.queryClient.query(
      t.layer.queries.entityQueryOptions({
        module: 'tasks',
        ref: `T-${String(n)}`,
        fetch: () =>
          Promise.resolve(
            ok(task(n, o.version ?? 1, { title: `Title ${String(n)}` }), {
              noStore: o.noStore === true,
            }),
          ),
      }),
    );
  };
  const readList = (items: Task[], o: { covered?: boolean; noStore?: boolean } = {}) => {
    if (o.covered !== false) t.coverage.cover('collection:tasks');
    return t.queryClient.query(
      t.layer.queries.listQueryOptions({
        module: 'tasks',
        collection: 'tasks',
        fetch: () => Promise.resolve(ok({ items }, { noStore: o.noStore === true })),
      }),
    );
  };
  const save = async () => {
    await persistQueryClientSave({
      queryClient: t.queryClient,
      persister: p.persister,
      buster: p.buster,
      dehydrateOptions: p.persistOptions.dehydrateOptions,
    });
    const record = store.dump().get(PERSIST_KEY) as { client: PersistedClient } | undefined;
    return record?.client.clientState.queries.map((q) => q.queryKey) ?? [];
  };
  const eligible = (n: number) => p.isEligible(entityKey('tasks', `T-${String(n)}`));
  return { store, flags, t, p, read, readList, save, eligible };
}

describe('eligibility matrix (D10)', () => {
  it('persists an allow-listed, covered, cacheable read in the current generation', async () => {
    const e = env();
    await e.read(1);
    expect(e.eligible(1)).toBe(true);
    expect(await e.save()).toEqual([entityKey('tasks', 'T-1')]);
  });

  it.each([
    ['not covered', { covered: false }],
    ['no-store', { noStore: true }],
  ])('does not persist a read that is %s', async (_n, opts) => {
    const e = env();
    await e.read(1, opts);
    expect(e.eligible(1)).toBe(false);
    expect(await e.save()).toEqual([]);
  });

  it('does not persist what the manifests did not allow-list', async () => {
    const e = env({ keys: ['tasks.list'] });
    await e.read(1);
    expect(await e.save()).toEqual([]);
  });

  it('does not persist for a guest, and a guest never persists after the flag flips', async () => {
    const e = env();
    await e.read(1);
    e.flags.guest = true;
    expect(await e.save()).toEqual([]);
  });

  it('never persists inbox, search, proposals, comments or shell data, even when listed', async () => {
    const e = env({
      keys: ['tasks.aux.inbox', 'tasks.aux.search', 'tasks.list', 'tasks.aux.counts'],
    });
    for (const name of ['inbox', 'search', 'counts']) {
      e.t.coverage.covered.add('x');
      await e.t.queryClient.query(
        e.t.layer.queries.auxQueryOptions({
          module: 'tasks',
          name,
          fetch: () => Promise.resolve(ok({ name })),
        }),
      );
    }
    const keys = await e.save();
    expect(keys.map((k) => (k as string[])[2])).not.toContain('inbox');
    expect(keys.map((k) => (k as string[])[2])).not.toContain('search');
    // aux queries have no realtime topic, so no read of them is a covered read.
    expect(keys).toEqual([]);
    await e.t.queryClient.query({
      queryKey: listKey('tasks', 'comments'),
      queryFn: () => ({ items: [] }),
    });
    expect(await e.save()).toEqual([]);
  });

  it('never persists a query that did not come from the factories', async () => {
    const e = env();
    await e.t.queryClient.query({ queryKey: entityKey('tasks', 'T-9'), queryFn: () => task(9, 1) });
    expect(e.eligible(9)).toBe(false);
    expect(await e.save()).toEqual([]);
  });

  it('never dehydrates mutations', () => {
    const e = env();
    expect(e.p.shouldDehydrateMutation()).toBe(false);
  });

  it('a list is eligible only when no row was changed by the ledger', async () => {
    const e = env();
    await e.readList([task(1, 1), task(2, 1)]);
    expect(e.p.isEligible(listKey('tasks', 'tasks'))).toBe(true);
    e.t.layer.ledger.addPending('T-2', { title: 'Pending' }, 'k');
    await e.readList([task(1, 1), task(2, 1)]);
    expect(e.p.isEligible(listKey('tasks', 'tasks'))).toBe(false);
    expect(await e.save()).toEqual([]);
  });
});

describe('manual writes (D10)', () => {
  const writes: [string, (e: ReturnType<typeof env>) => void][] = [
    [
      'a mutation response',
      (e) => {
        const id = e.t.layer.ledger.addPending('T-1', { title: 'x' }, 'k1');
        e.t.layer.ledger.settle('T-1', id, { snapshot: task(1, 2) });
      },
    ],
    ['an inline realtime snapshot', (e) => void e.t.layer.ledger.applyServer('T-1', task(1, 3), 0)],
    [
      'a list-row copy',
      (e) => void e.t.queryClient.setQueryData(entityKey('tasks', 'T-1'), task(1, 4)),
    ],
  ];
  it.each(writes)(
    '%s makes the query ineligible until its next eligible fetch',
    async (_n, write) => {
      const e = env();
      await e.read(1);
      expect(e.eligible(1)).toBe(true);
      write(e);
      expect(e.eligible(1)).toBe(false);
      expect(await e.save()).toEqual([]);
      await e.t.queryClient.invalidateQueries({ queryKey: entityKey('tasks', 'T-1') });
      await e.read(1, { version: 9 });
      expect(e.eligible(1)).toBe(true);
    },
  );

  it('a list row refreshed through another list makes the entity ineligible', async () => {
    const e = env();
    await e.read(1);
    await e.readList([task(1, 5, { title: 'Newer' })]);
    expect(e.eligible(1)).toBe(false);
  });

  it('a mutation response with no-store on a persistable entity is never saved', async () => {
    const e = env();
    await e.read(1);
    const id = e.t.layer.ledger.addPending('T-1', { title: 'Sensitive v2' }, 'k');
    e.t.layer.ledger.settle('T-1', id, { snapshot: task(1, 2, { title: 'Sensitive v2' }) });
    expect(JSON.stringify([...e.store.dump().values()])).not.toContain('Sensitive');
    await e.save();
    expect(JSON.stringify([...e.store.dump().values()])).not.toContain('Sensitive');
  });

  it('r3: an older cacheable GET cannot vouch for a newer no-store base', async () => {
    const e = env();
    await e.read(1);
    const d = deferred<ReturnType<typeof ok<Task>>>();
    e.t.coverage.cover('entity:T-1');
    const slow = e.t.queryClient.query({
      ...e.t.layer.queries.entityQueryOptions({
        module: 'tasks',
        ref: 'T-1',
        fetch: () => d.promise,
      }),
      staleTime: 0,
    });
    // Two patches are pending; the first one's no-store response (v2) arrives.
    const { ledger } = e.t.layer;
    const a = ledger.addPending('T-1', { title: 'A' }, 'ka');
    ledger.addPending('T-1', { title: 'B' }, 'kb');
    ledger.settle('T-1', a, { snapshot: task(1, 2, { title: 'SECRET v2' }) });
    d.resolve(ok(task(1, 1, { title: 'Title 1' })));
    await slow;
    expect(e.eligible(1)).toBe(false);
    await e.save();
    expect(JSON.stringify([...e.store.dump().values()])).not.toContain('SECRET');
    expect(await e.save()).toEqual([]);
  });
});

describe('quarantine and the generation (D25)', () => {
  it('an answer sent before a quarantine is re-sent; when the re-send fails nothing is cached or persistable', async () => {
    const e = env();
    const first = deferred<ReturnType<typeof ok<Task>>>();
    let calls = 0;
    e.t.coverage.cover('entity:T-1');
    const q = e.t.queryClient.query(
      e.t.layer.queries.entityQueryOptions({
        module: 'tasks',
        ref: 'T-1',
        fetch: () => (++calls === 1 ? first.promise : Promise.resolve(problem(404, 'not_found'))),
      }),
    );
    const caught = q.catch((x: unknown) => x);
    e.t.layer.generation.advance();
    e.t.layer.ledger.purge(['T-1']);
    first.resolve(ok(task(1, 1, { title: 'REVOKED' })));
    expect(await caught).toMatchObject({ kind: 'not_found' });
    expect(calls).toBe(2);
    expect(e.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    expect(e.eligible(1)).toBe(false);
    expect(JSON.stringify([...e.store.dump().values()])).not.toContain('REVOKED');
  });

  it('a read whose generation advanced before it succeeded is not eligible', async () => {
    const e = env();
    const key = entityKey('tasks', 'T-1');
    await e.t.queryClient.query({
      queryKey: key,
      queryFn: () => {
        e.p.reportRead(hashKey(key), { eligible: true, generation: 0, stillValid: () => true });
        e.t.layer.generation.advance();
        return task(1, 1);
      },
    });
    expect(e.p.isEligible(key)).toBe(false);
  });

  it('markIneligible and drop remove a query from the next save and from IndexedDB', async () => {
    const e = env();
    await e.read(1);
    await e.read(2);
    await e.save();
    e.p.markIneligible([entityKey('tasks', 'T-1')]);
    expect(await e.save()).toEqual([entityKey('tasks', 'T-2')]);
    await e.p.drop([entityKey('tasks', 'T-2')]);
    const record = e.store.dump().get(PERSIST_KEY) as { client: PersistedClient };
    expect(record.client.clientState.queries).toEqual([]);
    expect(e.eligible(2)).toBe(false);
  });

  it('clearAll empties the store and every eligibility', async () => {
    const e = env();
    await e.read(1);
    await e.save();
    await e.p.clearAll();
    expect(e.store.dump().size).toBe(0);
    expect(e.eligible(1)).toBe(false);
  });
});

describe('invalidated queries (round 5)', () => {
  function Wrapper({
    client,
    children,
  }: {
    client: ReturnType<typeof newQueryClient>;
    children: ReactNode;
  }) {
    return <QueryClientProvider client={client}>{children}</QueryClientProvider>;
  }

  it('an invalidated list is not saved next to a newer feed_seq, and is fetched after a restore', async () => {
    const e = env();
    e.p.setFeedSeqSource(() => 101);
    await e.readList([task(1, 1)]);
    expect(await e.save()).toEqual([listKey('tasks', 'tasks')]);
    // attach handled a change at feed_seq 101: the list is invalidated, the refetch is debounced.
    await e.t.queryClient.invalidateQueries({
      queryKey: listKey('tasks', 'tasks'),
      refetchType: 'none',
    });
    e.t.queryClient.setQueryData(entityKey('tasks', 'T-7'), task(7, 1));
    expect(await e.save()).toEqual([]);
    // Restoring that snapshot into a fresh client and mounting an observer fetches the list.
    let gets = 0;
    const fresh = env({ store: e.store });
    await persistQueryClientRestore({
      queryClient: fresh.t.queryClient,
      persister: fresh.p.persister,
      buster: fresh.p.buster,
      maxAge: MAX_AGE_MS,
    });
    const opts = fresh.t.layer.queries.listQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      fetch: () => {
        gets++;
        return Promise.resolve(ok({ items: [task(1, 2)] }));
      },
    });
    fresh.t.coverage.cover('collection:tasks');
    renderHook(() => useQuery(opts), {
      wrapper: ({ children }) => <Wrapper client={fresh.t.queryClient}>{children}</Wrapper>,
    });
    await waitFor(() => {
      expect(gets).toBe(1);
    });
  });
});

describe('storage', () => {
  it('saves the feed_seq with the cache and restores it for the same buster only', async () => {
    const e = env();
    e.p.setFeedSeqSource(() => 77);
    await e.read(1);
    await e.save();
    await expect(e.p.restoredFeedSeq()).resolves.toBe(77);
    const other = env({ store: e.store, release: 'r2' });
    await expect(other.p.restoredFeedSeq()).resolves.toBeUndefined();
  });

  it('M1: a queued save keeps the cursor captured with its snapshot, not a newer one', async () => {
    const e = env();
    let cursor = 100;
    e.p.setFeedSeqSource(() => cursor);
    await e.read(1);
    // An earlier storage operation is blocked, so the save waits in the queue.
    const gate = deferred<undefined>();
    const del = e.store.del;
    e.store.del = async (key) => {
      await gate.promise;
      await del(key);
    };
    const blocked = e.p.persister.removeClient();
    const saving = persistQueryClientSave({
      queryClient: e.t.queryClient,
      persister: e.p.persister,
      buster: e.p.buster,
      dehydrateOptions: e.p.persistOptions.dehydrateOptions,
    });
    cursor = 101; // a change arrives while the snapshot (cursor 100) is still queued
    gate.resolve(undefined);
    await blocked;
    await saving;
    const record = e.store.dump().get(PERSIST_KEY) as { feedSeq?: number } | undefined;
    expect(record?.feedSeq).toBe(100);
  });

  it('has maxAge 24 h and a buster of release and user id', () => {
    const e = env();
    expect(e.p.maxAge).toBe(24 * 60 * 60 * 1000);
    expect(e.p.buster).toBe('r1:u1');
    expect(e.p.persistOptions).toMatchObject({ maxAge: MAX_AGE_MS, buster: 'r1:u1' });
  });

  it('a different release or user discards the restored cache', async () => {
    const e = env();
    await e.read(1);
    await e.save();
    const other = env({ store: e.store, release: 'r2' });
    await persistQueryClientRestore({
      queryClient: other.t.queryClient,
      persister: other.p.persister,
      buster: other.p.buster,
      maxAge: MAX_AGE_MS,
    });
    expect(other.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
  });

  it('restores eligible queries, which stay saved', async () => {
    const e = env();
    await e.read(1);
    await e.save();
    const next = env({ store: e.store });
    await persistQueryClientRestore({
      queryClient: next.t.queryClient,
      persister: next.p.persister,
      buster: next.p.buster,
      maxAge: MAX_AGE_MS,
    });
    expect(next.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toMatchObject({
      version: 1,
    });
    expect(await next.save()).toEqual([entityKey('tasks', 'T-1')]);
  });

  it('an empty store restores nothing', async () => {
    const store = createMemoryStore();
    const persister = createPersister(store, { getFeedSeq: () => 5 });
    expect(await persister.restoreClient()).toBeUndefined();
    await persister.removeClient();
  });
});

describe('coalesced saving', () => {
  afterEach(() => {
    vi.useRealTimers();
  });

  const setup = () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const e = env();
    const writes: unknown[] = [];
    const set = e.store.set;
    e.store.set = (key, value) => {
      writes.push(structuredClone(value));
      return set(key, value);
    };
    const queries = () => {
      const record = e.store.dump().get(PERSIST_KEY) as { client: PersistedClient } | undefined;
      return record?.client.clientState.queries.map((q) => q.queryKey) ?? [];
    };
    return { e, writes, queries, stop: e.p.startSaving(e.t.queryClient) };
  };

  it('many cache events within one second make one write', async () => {
    const { e, writes, stop } = setup();
    await e.read(1);
    await e.read(2);
    await e.readList([task(1, 1), task(2, 1)]);
    expect(writes).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(SAVE_INTERVAL_MS - 1);
    expect(writes).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(writes).toHaveLength(1);
    // Nothing more happened: no further write.
    await vi.advanceTimersByTimeAsync(5 * SAVE_INTERVAL_MS);
    expect(writes).toHaveLength(1);
    // A later event starts the next window.
    await e.read(3);
    await vi.advanceTimersByTimeAsync(SAVE_INTERVAL_MS);
    expect(writes).toHaveLength(2);
    stop();
  });

  it('computes the snapshot when the write runs: a drop in between is not undone', async () => {
    const { e, queries, stop } = setup();
    await e.read(1);
    await e.read(2);
    await e.p.drop([entityKey('tasks', 'T-1')]);
    await vi.advanceTimersByTimeAsync(SAVE_INTERVAL_MS);
    await vi.advanceTimersByTimeAsync(0);
    expect(queries()).toEqual([entityKey('tasks', 'T-2')]);
    stop();
  });

  it('clearAll cancels the pending write and leaves the store empty', async () => {
    const { e, writes, stop } = setup();
    await e.read(1);
    await e.p.clearAll();
    await vi.advanceTimersByTimeAsync(3 * SAVE_INTERVAL_MS);
    expect(writes).toHaveLength(0);
    expect(e.store.dump().has(PERSIST_KEY)).toBe(false);
    stop();
  });

  it('stopping cancels the pending write', async () => {
    const { e, writes, stop } = setup();
    await e.read(1);
    stop();
    await vi.advanceTimersByTimeAsync(3 * SAVE_INTERVAL_MS);
    expect(writes).toHaveLength(0);
  });
});

describe('restore honours the current authorization (B2)', () => {
  const restore = async (e: ReturnType<typeof env>) => {
    await persistQueryClientRestore({
      queryClient: e.t.queryClient,
      persister: e.p.persister,
      buster: e.p.buster,
      maxAge: MAX_AGE_MS,
    });
  };
  const saved = async (options: Parameters<typeof env>[0] = {}) => {
    const e = env(options);
    e.p.setFeedSeqSource(() => 9);
    await e.read(1);
    await e.readList([task(5, 1)]);
    expect(await e.save()).toHaveLength(2);
    return e.store;
  };
  const stored = (store: ReturnType<typeof createMemoryStore>) => store.dump().has(PERSIST_KEY);

  it('a member snapshot is not restored for a guest, and the store is emptied', async () => {
    const store = await saved();
    const next = env({ store, guest: true });
    await restore(next);
    expect(next.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    expect(next.t.queryClient.getQueryCache().getAll()).toHaveLength(0);
    expect(stored(store)).toBe(false);
  });

  it('a query whose module no longer allow-lists it is not hydrated', async () => {
    const store = await saved();
    const next = env({ store, keys: ['tasks.list'] });
    await restore(next);
    expect(next.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    expect(next.t.queryClient.getQueryData(listKey('tasks', 'tasks'))).toBeDefined();
    expect(next.eligible(1)).toBe(false);
    expect(await next.save()).toEqual([listKey('tasks', 'tasks')]);
  });

  it('a changed authorization context discards the snapshot entirely', async () => {
    const store = await saved();
    const next = env({ store, context: 'ctx-other' });
    await restore(next);
    expect(next.t.queryClient.getQueryCache().getAll()).toHaveLength(0);
    expect(stored(store)).toBe(false);
  });

  it('the replay cursor of a discarded snapshot is not offered either', async () => {
    const store = await saved();
    const next = env({ store, context: 'ctx-other' });
    await expect(next.p.restoredFeedSeq()).resolves.toBeUndefined();
    const guest = env({ store, guest: true });
    await expect(guest.p.restoredFeedSeq()).resolves.toBeUndefined();
  });

  it('an unchanged context restores as before, with its cursor', async () => {
    const store = await saved();
    const next = env({ store });
    await expect(next.p.restoredFeedSeq()).resolves.toBe(9);
    await restore(next);
    expect(next.t.queryClient.getQueryData(entityKey('tasks', 'T-1'))).toMatchObject({
      version: 1,
    });
    expect(next.t.queryClient.getQueryData(listKey('tasks', 'tasks'))).toBeDefined();
  });

  it('the context covers user, role, data classes, features and modules, order-free', () => {
    const base = {
      user: { id: 'u1' },
      role: 'member',
      data_classes: ['internal', 'public'],
      features: ['a', 'b'],
      modules: ['tasks', 'notes'],
    } as never;
    const same = {
      user: { id: 'u1' },
      role: 'member',
      data_classes: ['public', 'internal'],
      features: ['b', 'a'],
      modules: ['notes', 'tasks'],
    } as never;
    expect(authorizationContext(base)).toBe(authorizationContext(same));
    for (const change of [
      { user: { id: 'u2' } },
      { role: 'guest' },
      { data_classes: ['public'] },
      { features: ['a'] },
      { modules: ['tasks'] },
    ]) {
      expect(authorizationContext({ ...(base as object), ...change } as never)).not.toBe(
        authorizationContext(base),
      );
    }
  });
});
