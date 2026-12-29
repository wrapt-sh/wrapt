import { ApiError, auxKey, entityKey, listKey } from '@wrapt/api-client/query';
import { hashKey, InfiniteQueryObserver, QueryClientProvider } from '@tanstack/react-query';
import { renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { deferred, makeLayer, ok, problem, task, type Task } from '@/test/data-layer';
import { setDataLayer } from './current';
import { entityQuery, useEntity } from './entity';
import { invalidateQueries } from './bound-queries';
import { createMemoryStore } from './persistence';
import { infiniteListQueryOptions } from './bound-queries';
import { MAX_RESENDS } from './queries';

afterEach(() => {
  setDataLayer(undefined);
});

describe('query factories', () => {
  it('build convention keys', () => {
    const { layer } = makeLayer();
    const fetch = vi.fn();
    expect(
      layer.queries.entityQueryOptions({ module: 'tasks', ref: 'T-1', fetch }).queryKey,
    ).toEqual(entityKey('tasks', 'T-1'));
    expect(
      layer.queries.listQueryOptions({
        module: 'tasks',
        collection: 'tasks',
        params: { q: 1 },
        fetch,
      }).queryKey,
    ).toEqual(listKey('tasks', 'tasks', { q: 1 }));
    expect(
      layer.queries.auxQueryOptions({ module: 'tasks', name: 'counts', fetch }).queryKey,
    ).toEqual(auxKey('tasks', 'counts'));
  });

  it('pass the AbortSignal and return the unwrapped data', async () => {
    const { layer, queryClient } = makeLayer();
    const fetch = vi.fn((signal: AbortSignal) =>
      Promise.resolve(ok(task(1, signal.aborted ? 0 : 1))),
    );
    const data = await queryClient.query(
      layer.queries.entityQueryOptions({ module: 'tasks', ref: 'T-1', fetch }),
    );
    expect(data).toEqual(task(1, 1));
    expect(fetch.mock.calls[0]?.[0]).toBeInstanceOf(AbortSignal);
  });

  it('throw an ApiError for an error result and cache nothing', async () => {
    const { layer, queryClient } = makeLayer();
    const opts = layer.queries.entityQueryOptions({
      module: 'tasks',
      ref: 'T-1',
      fetch: () => Promise.resolve(problem(404, 'not_found')),
    });
    const error = await queryClient.query(opts).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect(error).toMatchObject({ kind: 'not_found' });
    expect(queryClient.getQueryData(entityKey('tasks', 'T-1'))).toBeUndefined();
    expect(layer.ledger.derive('T-1')).toBeUndefined();
  });

  it('records no-store: only a covered read without it is eligible for persistence', async () => {
    const mk = () =>
      makeLayer({
        persist: {
          store: createMemoryStore(),
          release: '2026.10.23',
          userId: 'u1',
          persistKeys: () => ['tasks.entity'],
          isGuest: () => false,
        },
      });
    const read = async (t: ReturnType<typeof mk>, n: number, noStore: boolean) => {
      t.coverage.cover(`entity:T-${String(n)}`);
      const opts = t.layer.queries.entityQueryOptions({
        module: 'tasks',
        ref: `T-${String(n)}`,
        fetch: () => Promise.resolve(ok(task(n, 1), { noStore })),
      });
      await t.queryClient.query(opts);
      return t.layer.persistence?.isEligible(entityKey('tasks', `T-${String(n)}`));
    };
    const t = mk();
    expect(await read(t, 1, false)).toBe(true);
    expect(await read(t, 2, true)).toBe(false);
  });

  it('applies list rows to the ledger and returns the derived rows', async () => {
    const { layer, queryClient } = makeLayer();
    const rows = [task(1, 1), task(2, 1)];
    layer.ledger.addPending('T-2', { title: 'Renamed' }, 'key-1');
    // A pending patch needs a base: the first list read provides it.
    const data = await queryClient.query(
      layer.queries.listQueryOptions({
        module: 'tasks',
        collection: 'tasks',
        fetch: () => Promise.resolve(ok({ items: rows })),
      }),
    );
    expect(data.items[1]?.title).toBe('Renamed');
    expect(layer.ledger.derive('T-1')).toBe(rows[0]);
  });
});

describe('partial list queries (WK1 A2, D4)', () => {
  it('exposes epoch-aware invalidation through the SDK binding', async () => {
    const { layer, queryClient } = makeLayer();
    const key = entityKey('tasks', 'T-1');
    queryClient.setQueryData(key, task(1, 1));
    await invalidateQueries({ queryKey: key, exact: true });
    expect(layer.readEpochs.current(JSON.stringify(key))).toBe(1);
  });
  it('preserves full fields, invalidates a newer row once through epochs, then takes a full read', async () => {
    const { layer, queryClient } = makeLayer();
    const entity = entityKey('tasks', 'T-1');
    const full = { ...task(1, 1), description_md: 'Full text' };
    queryClient.setQueryData(entity, full);
    layer.ledger.applyServer('T-1', full, 0);
    const invalidate = vi.spyOn(layer.readEpochs, 'invalidate');
    let version = 1;
    const options = layer.queries.listQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      partialRows: true,
      fetch: () =>
        Promise.resolve(
          ok({ groups: [{ key: 'todo', count: 1, items: [{ key: 'T-1', version }] }] }),
        ),
    });
    await queryClient.query({ ...options, staleTime: 0 });
    expect(queryClient.getQueryData(entity)).toHaveProperty('description_md', 'Full text');
    expect(invalidate).not.toHaveBeenCalled();
    version = 2;
    await queryClient.query({ ...options, staleTime: 0 });
    expect(queryClient.getQueryData(entity)).toHaveProperty('description_md', 'Full text');
    expect(invalidate).toHaveBeenCalledTimes(1);
    expect(layer.readEpochs.current(JSON.stringify(entity))).toBe(1);
    await queryClient.query({ ...options, staleTime: 0 });
    expect(invalidate).toHaveBeenCalledTimes(1);
    await queryClient.query(
      layer.queries.entityQueryOptions({
        module: 'tasks',
        ref: 'T-1',
        fetch: () => Promise.resolve(ok({ ...task(1, 2), description_md: 'Fresh text' })),
      }),
    );
    expect(queryClient.getQueryData(entity)).toHaveProperty('description_md', 'Fresh text');
  });

  it('a list row after quarantine contains no purged fields', async () => {
    const { layer, queryClient } = makeLayer();
    layer.ledger.applyServer('T-1', { ...task(1, 9), description_md: 'Private text' }, 0);
    layer.generation.advance();
    layer.ledger.purge(['T-1']);
    const data = await queryClient.query(
      layer.queries.listQueryOptions({
        module: 'tasks',
        collection: 'tasks',
        partialRows: true,
        fetch: () => Promise.resolve(ok({ items: [{ key: 'T-1', version: 1 }] })),
      }),
    );
    expect(data.items[0]).toEqual({ key: 'T-1', version: 1 });
  });
});

describe('infinite list query factories', () => {
  interface Page {
    items: Task[];
    next_cursor: string | null;
  }
  const page = (n: number, cursor: string | null = null): Page => ({
    items: [task(n, 1)],
    next_cursor: cursor,
  });

  it('builds the list key, initial cursor and next-page callback through the bound export', () => {
    makeLayer();
    const opts = infiniteListQueryOptions({
      module: 'shell',
      collection: 'inbox',
      params: { tab: 'done' },
      fetch: () => Promise.resolve(ok(page(1))),
      initialPageParam: null as string | null,
      getNextPageParam: (last: Page) => last.next_cursor,
    });
    expect(opts.queryKey).toEqual(listKey('shell', 'inbox', { tab: 'done' }));
    expect(opts.initialPageParam).toBeNull();
    expect(opts.getNextPageParam(page(1, 'next'))).toBe('next');
  });

  it('waits for coverage once for an observed page, including its epoch re-send', async () => {
    const { layer, queryClient, coverage } = makeLayer();
    const first = deferred<ReturnType<typeof ok<Page>>>();
    const fetch = vi
      .fn<(cursor: string | null, signal: AbortSignal) => Promise<ReturnType<typeof ok<Page>>>>()
      .mockResolvedValue(ok(page(2)))
      .mockImplementationOnce(() => first.promise);
    const covered = vi.spyOn(coverage, 'whenCovered');
    const opts = layer.queries.infiniteListQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      fetch,
      initialPageParam: null as string | null,
      getNextPageParam: (last: Page) => last.next_cursor,
    });
    const observer = new InfiniteQueryObserver(queryClient, opts);
    const off = observer.subscribe(() => undefined);
    try {
      expect(covered).toHaveBeenCalledOnce();
      expect(fetch).not.toHaveBeenCalled();
      coverage.cover('collection:tasks');
      await waitFor(() => {
        expect(fetch).toHaveBeenCalledOnce();
      });
      await layer.readEpochs.invalidate({ queryKey: opts.queryKey, refetchType: 'none' });
      first.resolve(ok(page(1)));
      await waitFor(() => {
        expect(observer.getCurrentResult().isSuccess).toBe(true);
      });
      expect(fetch).toHaveBeenCalledTimes(2);
      expect(covered).toHaveBeenCalledOnce();
      expect(
        fetch.mock.calls.every(
          ([cursor, signal]) => cursor === null && signal instanceof AbortSignal,
        ),
      ).toBe(true);
      expect(observer.getCurrentResult().data?.pages).toEqual([page(2)]);
    } finally {
      off();
      layer.dispose();
      queryClient.clear();
    }
  });

  it('re-sends the same page parameter when its read epoch moves', async () => {
    const { layer, queryClient } = makeLayer();
    const first = deferred<ReturnType<typeof ok<Page>>>();
    const fetch = vi
      .fn<(cursor: string) => Promise<ReturnType<typeof ok<Page>>>>()
      .mockResolvedValue(ok(page(2)))
      .mockImplementationOnce(() => first.promise);
    const opts = layer.queries.infiniteListQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      fetch,
      initialPageParam: 'start',
      getNextPageParam: (last: Page) => last.next_cursor,
    });
    const pending = queryClient.infiniteQuery(opts);
    await layer.readEpochs.invalidate({ queryKey: opts.queryKey, refetchType: 'none' });
    first.resolve(ok(page(1)));
    const data = await pending;
    expect(fetch.mock.calls.map(([cursor]) => cursor)).toEqual(['start', 'start']);
    expect(data.pages).toEqual([page(2)]);
    expect(layer.ledger.derive('T-1')).toBeUndefined();
    expect(layer.ledger.derive('T-2')).toEqual(task(2, 1));
  });

  it('fails after the allowed re-sends when authorization keeps changing', async () => {
    const { layer, queryClient } = makeLayer();
    const fetch = vi.fn(() => {
      layer.generation.advance();
      return Promise.resolve(ok(page(1)));
    });
    const opts = layer.queries.infiniteListQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      fetch,
      initialPageParam: null,
      getNextPageParam: (last: Page) => last.next_cursor,
    });
    await expect(queryClient.infiniteQuery(opts)).rejects.toMatchObject({
      kind: 'network',
      status: 0,
      message: 'Access changed while loading',
    });
    expect(fetch).toHaveBeenCalledTimes(MAX_RESENDS + 1);
    expect(queryClient.getQueryData(opts.queryKey)).toBeUndefined();
    expect(layer.ledger.derive('T-1')).toBeUndefined();
  });

  it('offers each page row with a ref or key to the ledger and derives pending patches', async () => {
    const { layer, queryClient } = makeLayer();
    const keyed = { ...task(2, 1), ref: undefined, key: 'T-2' };
    const withoutRef = { version: 1, title: 'No ref' };
    const invalid = { ref: 'T-3', title: 'No version' };
    layer.ledger.addPending('T-2', { title: 'Renamed' }, 'key-1');
    const opts = layer.queries.infiniteListQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      fetch: () => Promise.resolve(ok({ items: [task(1, 1), keyed, withoutRef, invalid] })),
      initialPageParam: null,
      getNextPageParam: () => undefined,
    });
    const data = await queryClient.infiniteQuery(opts);
    expect(layer.ledger.derive('T-1')).toEqual(task(1, 1));
    expect(layer.ledger.derive('T-2')).toMatchObject({ title: 'Renamed' });
    expect(layer.ledger.derive('T-3')).toBeUndefined();
    expect(data.pages[0]?.items).toEqual([
      task(1, 1),
      { ...keyed, title: 'Renamed' },
      withoutRef,
      invalid,
    ]);
  });

  it('never reports a covered, unchanged infinite page eligible for persistence', async () => {
    const { layer, queryClient, coverage } = makeLayer({
      persist: {
        store: createMemoryStore(),
        release: '2026.10.24',
        userId: 'u1',
        persistKeys: () => ['tasks.list'],
        isGuest: () => false,
      },
    });
    coverage.cover('collection:tasks');
    const persistence = layer.persistence;
    if (!persistence) throw new Error('Persistence was not created');
    const report = vi.spyOn(persistence, 'reportRead');
    const opts = layer.queries.infiniteListQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      fetch: () => Promise.resolve(ok(page(1))),
      initialPageParam: null,
      getNextPageParam: (last: Page) => last.next_cursor,
    });
    await queryClient.infiniteQuery(opts);
    expect(report).toHaveBeenCalledWith(
      hashKey(opts.queryKey),
      expect.objectContaining({ eligible: false, generation: 0 }),
    );
    expect(persistence.isEligible(opts.queryKey)).toBe(false);
  });

  it('invalidates every loaded page with fresh cursors so moving rows are not lost', async () => {
    const { layer, queryClient, coverage } = makeLayer();
    coverage.cover('collection:tasks');
    let refreshed = false;
    const fetch = vi.fn((cursor: string | null) => {
      const pages = refreshed
        ? new Map([
            [null, page(4, 'new-2')],
            ['new-2', page(1, 'new-3')],
            ['new-3', page(2)],
          ])
        : new Map([
            [null, page(1, 'old-2')],
            ['old-2', page(2, 'old-3')],
            ['old-3', page(3)],
          ]);
      const result = pages.get(cursor);
      if (!result) throw new Error(`Unexpected cursor ${String(cursor)}`);
      return Promise.resolve(ok(result));
    });
    const opts = layer.queries.infiniteListQueryOptions({
      module: 'tasks',
      collection: 'tasks',
      fetch,
      initialPageParam: null as string | null,
      getNextPageParam: (last: Page) => last.next_cursor,
    });
    const observer = new InfiniteQueryObserver(queryClient, opts);
    const off = observer.subscribe(() => undefined);
    try {
      await waitFor(() => {
        expect(observer.getCurrentResult().isSuccess).toBe(true);
      });
      await observer.fetchNextPage();
      await observer.fetchNextPage();
      expect(observer.getCurrentResult().data?.pages).toHaveLength(3);
      fetch.mockClear();
      refreshed = true;
      await layer.readEpochs.invalidate({ queryKey: opts.queryKey });
      expect(fetch.mock.calls.map(([cursor]) => cursor)).toEqual([null, 'new-2', 'new-3']);
      expect(observer.getCurrentResult().data?.pageParams).toEqual([null, 'new-2', 'new-3']);
      expect(
        observer
          .getCurrentResult()
          .data?.pages.flatMap((value) => value.items.map((row) => row.ref)),
      ).toEqual(['T-4', 'T-1', 'T-2']);
    } finally {
      off();
      layer.dispose();
      queryClient.clear();
    }
  });
});

describe('entityQuery', () => {
  it('returns the spec options with the canonical ref', () => {
    makeLayer();
    expect(entityQuery('t-205')?.queryKey).toEqual(entityKey('tasks', 'T-205'));
    expect(entityQuery('T-205#c-1')?.queryKey).toEqual(entityKey('tasks', 'T-205'));
  });

  it('is undefined for an unknown prefix, an unparsable ref and a gated module', () => {
    makeLayer();
    expect(entityQuery('ZZ-1')).toBeUndefined();
    expect(entityQuery('not a ref')).toBeUndefined();
    expect(entityQuery('C-1')).toBeUndefined();
  });

  it('resolves a gated module once its feature is on', () => {
    makeLayer({ features: ['module.crm'] });
    expect(entityQuery('C-1')?.queryKey).toEqual(entityKey('crm', 'C-1'));
  });

  it('resolves the shell spec', () => {
    makeLayer();
    expect(entityQuery('PC-88')?.queryKey).toEqual(entityKey('shell', 'PC-88'));
  });
});

describe('useEntity', () => {
  function wrapperFor(client: ReturnType<typeof makeLayer>['queryClient']) {
    return ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    );
  }

  it('shows a cached list row at once, then the fetched entity', async () => {
    const d = deferred<ReturnType<typeof ok<Task>>>();
    const { layer, queryClient, coverage } = makeLayer({ fetchTask: () => d.promise });
    coverage.cover('entity:T-205');
    queryClient.setQueryData(listKey('tasks', 'tasks'), {
      items: [task(205, 1, { title: 'Row' })],
    });
    const { result } = renderHook(() => useEntity('t-205'), { wrapper: wrapperFor(queryClient) });
    expect(result.current.data).toMatchObject({ title: 'Row' });
    expect(result.current.isPlaceholderData).toBe(true);
    d.resolve(ok(task(205, 2, { title: 'Fetched' })));
    await waitFor(() => {
      expect(result.current.data).toMatchObject({ title: 'Fetched' });
    });
    expect(layer.ledger.derive('T-205')?.version).toBe(2);
  });

  it('shows nothing for a gated ref, also when the shell holds a view of its own of it', () => {
    const { queryClient } = makeLayer();
    queryClient.setQueryData(entityKey('shell', 'C-1'), { ref: 'C-1', name: 'Northwind Trading' });
    const { result } = renderHook(() => useEntity('C-1'), { wrapper: wrapperFor(queryClient) });
    expect(result.current.data).toBeUndefined();
  });

  it('never fetches an unknown ref', () => {
    const fetchTask = vi.fn();
    const { queryClient } = makeLayer({ fetchTask });
    const { result } = renderHook(() => useEntity('ZZ-1'), { wrapper: wrapperFor(queryClient) });
    expect(result.current.data).toBeUndefined();
    expect(result.current.fetchStatus).toBe('idle');
    expect(fetchTask).not.toHaveBeenCalled();
  });
});
