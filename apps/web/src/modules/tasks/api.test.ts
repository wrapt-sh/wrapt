import { http, HttpResponse, type JsonBodyType } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { invalidateQueries, listQueryOptions } from '@/shell/sdk';
import { auxKey, entityKey, listKey, unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import { QueryClient, InfiniteQueryObserver, type QueryKey } from '@tanstack/react-query';
import * as api from './api';
import type { TaskQueryRequest } from './types';

// Transport is real; factory processing and read epochs are exercised in data/queries.test.tsx.
vi.mock('@/shell/sdk', async (importOriginal) => {
  const sdk = await importOriginal<typeof import('@/shell/sdk')>();
  const options = <T>(
    queryKey: QueryKey,
    fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>,
  ) => ({
    queryKey,
    queryFn: async ({ signal }: { signal: AbortSignal }) => unwrap(await fetch(signal)),
  });
  return {
    ...sdk,
    entityQueryOptions: <T>(args: {
      module: 'tasks';
      ref: string;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(entityKey(args.module, args.ref), args.fetch),
    listQueryOptions: vi.fn(
      <T>(args: {
        module: 'tasks';
        collection: string;
        params?: unknown;
        partialRows?: boolean;
        fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
      }) => options(listKey(args.module, args.collection, args.params), args.fetch),
    ),
    auxQueryOptions: <T>(args: {
      module: 'tasks';
      name: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(auxKey(args.module, args.name, args.params), args.fetch),
    invalidateQueries: vi.fn(() => Promise.resolve()),
  };
});

interface Seen {
  method: string;
  path: string;
  headers: Headers;
  body: unknown;
}
const seen: Seen[] = [];
let respond: (path: string, body: unknown) => JsonBodyType = () => ({ key: 'T-1' });
const noContent = new Set([
  'DELETE /api/v1/tasks/T-1',
  'DELETE /api/v1/tasks/T-1/relations/r1',
  'POST /api/v1/tasks/T-1:subscribe',
  'POST /api/v1/tasks/T-1:unsubscribe',
]);
const server = setupServer(
  http.all('/api/v1/*', async ({ request }) => {
    const text = await request.text();
    const path = new URL(request.url).pathname;
    const body: unknown = text === '' ? undefined : (JSON.parse(text) as unknown);
    seen.push({ method: request.method, path, headers: request.headers, body });
    return noContent.has(`${request.method} ${path}`)
      ? new HttpResponse(null, { status: 204 })
      : HttpResponse.json(respond(path, body));
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  seen.length = 0;
  respond = () => ({ key: 'T-1' });
  vi.clearAllMocks();
});
afterAll(() => {
  server.close();
});

describe('Tasks factories (WK1 A1, D2)', () => {
  it('keys parent ref batches by sorted distinct keys (M3)', () => {
    expect(api.parentRefsQuery(['T-7', 'T-1', 'T-7']).queryKey).toEqual([
      'tasks',
      'aux',
      'parent-refs',
      ['T-1', 'T-7'],
    ]);
    expect(api.parentRefsQuery(['T-1', 'T-7']).queryKey).toEqual(
      api.parentRefsQuery(['T-7', 'T-1']).queryKey,
    );
  });
  it('keeps an ungrouped list flat while reading a coherent continuation chain (B3)', async () => {
    respond = (_path, body) => ({
      items: [{ key: (body as { cursor?: string }).cursor ? 'T-2' : 'T-1' }],
      next_cursor: (body as { cursor?: string }).cursor ? null : 'next',
    });
    const client = new QueryClient();
    const observer = new InfiniteQueryObserver(client, api.groupChainQuery({ limit: 100 }, null));
    const unsubscribe = observer.subscribe(() => undefined);
    try {
      await observer.refetch();
      await observer.fetchNextPage();
      expect(seen.map((r) => r.body)).toEqual([
        { limit: 100, cursor: null },
        { limit: 100, cursor: 'next' },
      ]);
      expect(observer.getCurrentResult().data?.pages).toHaveLength(2);
    } finally {
      unsubscribe();
      client.clear();
    }
  });
  it('uses SDK convention keys, partial rows, full watch rows and catalogue staleness', () => {
    const params = { limit: 100 };
    expect(api.taskQuery('T-1').queryKey).toEqual(['tasks', 'entity', 'T-1']);
    expect(api.taskListQuery(params).queryKey).toEqual(['tasks', 'list', 'tasks', params]);
    expect(api.groupChainQuery({ group_by: { field: 'status' } }, 'todo').queryKey).toEqual([
      'tasks',
      'list',
      'tasks',
      { group_by: { field: 'status' }, group_key: 'todo' },
    ]);
    expect(api.taskWatchQuery('T-1').queryKey).toEqual(['tasks', 'list', 'tasks', { task: 'T-1' }]);
    expect(api.subtasksQuery('T-1').queryKey).toEqual([
      'tasks',
      'list',
      'tasks',
      { parent: 'T-1' },
    ]);
    expect(api.relationsQuery('T-1').queryKey).toEqual([
      'tasks',
      'list',
      'tasks',
      { relations: 'T-1' },
    ]);
    // The type catalogue is static: 10 minutes (PF-30).
    expect(api.typesQuery().staleTime).toBe(600_000);
    for (const [factory, name] of [
      [api.typesQuery, 'types'],
      [api.labelsQuery, 'labels'],
      [api.builtinViewsQuery, 'builtin-views'],
    ] as const) {
      expect(factory().queryKey).toEqual(['tasks', 'aux', name]);
      expect(factory().staleTime).toBe(name === 'types' ? 600_000 : 300_000);
    }
    expect(api.typeCountsQuery(params).queryKey).toEqual([
      'tasks',
      'list',
      'tasks',
      { ...params, counts: 'type' },
    ]);
    expect(api.suggestedCountQuery().queryKey).toEqual([
      'tasks',
      'list',
      'tasks',
      { counts: 'suggested' },
    ]);
    expect(vi.mocked(listQueryOptions).mock.calls.map(([args]) => args.partialRows)).toEqual([
      true,
      true,
      undefined,
      true,
      undefined,
      true,
      true,
    ]);
  });

  it('reads entities, watches, relations and catalogues on the exact routes', async () => {
    const queryClient = new QueryClient();
    try {
      await queryClient.query(api.taskQuery('T-1'));
      await queryClient.query(api.taskWatchQuery('T-1'));
      await queryClient.query(api.relationsQuery('T-1'));
      await queryClient.query(api.typesQuery());
      await queryClient.query(api.labelsQuery());
      await queryClient.query(api.builtinViewsQuery());
      expect(seen.map((r) => `${r.method} ${r.path}`)).toEqual([
        'GET /api/v1/tasks/T-1',
        'GET /api/v1/tasks/T-1',
        'GET /api/v1/tasks/T-1/relations',
        'GET /api/v1/tasks/types',
        'GET /api/v1/tasks/labels',
        'GET /api/v1/tasks/views',
      ]);
      expect(queryClient.getQueryData(api.taskWatchQuery('T-1').queryKey)).toEqual({
        items: [{ key: 'T-1' }],
        next_cursor: null,
      });
    } finally {
      queryClient.clear();
    }
  });

  it('queries lists, children, type counts and suggestion totals with the correct bodies', async () => {
    const queryClient = new QueryClient();
    respond = () => ({ items: [], next_cursor: null });
    const request: TaskQueryRequest = { text: 'checkout', completed_window: '7d', limit: 100 };
    try {
      await queryClient.query(api.taskListQuery(request));
      await queryClient.query(api.subtasksQuery('T-1'));
      await queryClient.query(api.typeCountsQuery(request));
      await queryClient.query(api.suggestedCountQuery());
      expect(seen.map((r) => [r.method, r.path, r.body])).toEqual([
        ['POST', '/api/v1/tasks:query', request],
        [
          'POST',
          '/api/v1/tasks:query',
          {
            filter: { field: 'parent', op: 'eq', value: 'T-1' },
            completed_window: 'all',
            limit: 50,
          },
        ],
        [
          'POST',
          '/api/v1/tasks:query',
          { ...request, include_total: false, group_by: { field: 'type', per_group_limit: 1 } },
        ],
        [
          'POST',
          '/api/v1/tasks:query',
          {
            filter: { field: 'status', op: 'eq', value: 'suggested' },
            include_suggested: true,
            include_total: true,
            limit: 1,
          },
        ],
      ]);
    } finally {
      queryClient.clear();
    }
  });

  it.each(['insert', 'move'])(
    'refetches a coherent expanded group chain after an %s across its boundary',
    async (change) => {
      const client = new QueryClient();
      let keys = ['T-1', 'T-2', 'T-3'];
      respond = (_path, body) => {
        const cursor = (body as TaskQueryRequest).cursor;
        const start = cursor ? keys.indexOf(cursor) + 1 : 0;
        const items = keys.slice(start, start + 2).map((key) => ({ key }));
        const last = items.at(-1)?.key ?? null;
        return {
          groups: [
            {
              key: 'todo',
              count: keys.length,
              items,
              next_cursor: start + 2 < keys.length ? last : null,
            },
          ],
        };
      };
      const observer = new InfiniteQueryObserver(
        client,
        api.groupChainQuery({ group_by: { field: 'status', per_group_limit: 2 } }, 'todo'),
      );
      try {
        await observer.refetch();
        await observer.fetchNextPage();
        expect(seen.map((r) => r.body)).toEqual([
          { group_by: { field: 'status', per_group_limit: 2, group_key: 'todo' }, cursor: null },
          { group_by: { field: 'status', per_group_limit: 2, group_key: 'todo' }, cursor: 'T-2' },
        ]);
        keys = change === 'insert' ? ['T-0', ...keys] : ['T-3', 'T-1', 'T-2'];
        const next = await observer.refetch();
        const shown = next.data?.pages.flatMap((p) =>
          ('groups' in p ? p.groups.flatMap((g) => g.items) : p.items).map((r) => r.key),
        );
        expect(shown).toEqual(keys);
        expect(new Set(shown).size).toBe(keys.length);
        expect((seen.at(-1)?.body as TaskQueryRequest).cursor).toBe('T-1');
      } finally {
        observer.destroy();
        client.clear();
      }
    },
  );

  it('invalidates all Tasks lists and only the affected entities, including both relation ends', async () => {
    const client = new QueryClient();
    await api.addRelation('T-1', { kind: 'blocks', target: 'T-2' }, 'action');
    const filters = vi.mocked(invalidateQueries).mock.calls[0]?.[0];
    const keys = [
      api.taskQuery('T-1').queryKey,
      api.taskQuery('T-2').queryKey,
      api.taskQuery('T-3').queryKey,
      api.taskWatchQuery('T-3').queryKey,
      api.relationsQuery('T-3').queryKey,
      listKey('notes', 'notes'),
      api.labelsQuery().queryKey,
    ];
    expect(
      keys.map((key) =>
        filters?.predicate?.(client.getQueryCache().build(client, { queryKey: key })),
      ),
    ).toEqual([true, true, false, true, true, false, false]);
    client.clear();
  });
});

describe('people’s writes (WK1 A1, D12)', () => {
  const cases = [
    [
      'create',
      'POST',
      '/api/v1/tasks',
      { title: 'Checkout' },
      () => api.createTask({ title: 'Checkout' }, 'action'),
    ],
    [
      'patch',
      'PATCH',
      '/api/v1/tasks/T-1',
      { custom: { kind: 'bug' } },
      () => api.patchTask('T-1', { custom: { kind: 'bug' } }, 'action'),
    ],
    [
      'move',
      'POST',
      '/api/v1/tasks/T-1:move',
      { status: 'todo', after: 'T-2' },
      () => api.moveTask('T-1', { status: 'todo', after: 'T-2' }, 'action'),
    ],
    [
      'description',
      'POST',
      '/api/v1/tasks/T-1:editDescription',
      { base_rev: 2, markdown: 'Text' },
      () => api.editDescription('T-1', { base_rev: 2, markdown: 'Text' }, 'action'),
    ],
    [
      'accept',
      'POST',
      '/api/v1/tasks/T-1:accept',
      { status: 'backlog' },
      () => api.acceptTask('T-1', { status: 'backlog' }, 'action'),
    ],
    [
      'dismiss',
      'POST',
      '/api/v1/tasks/T-1:dismiss',
      { reason: 'duplicate', merged_into: 'T-2' },
      () => api.dismissTask('T-1', { reason: 'duplicate', merged_into: 'T-2' }, 'action'),
    ],
    [
      'restore',
      'POST',
      '/api/v1/tasks/T-1:restore',
      undefined,
      () => api.restoreTask('T-1', 'action'),
    ],
    [
      'archive',
      'POST',
      '/api/v1/tasks/T-1:archive',
      undefined,
      () => api.archiveTask('T-1', 'action'),
    ],
    [
      'unarchive',
      'POST',
      '/api/v1/tasks/T-1:unarchive',
      undefined,
      () => api.unarchiveTask('T-1', 'action'),
    ],
    ['delete', 'DELETE', '/api/v1/tasks/T-1', undefined, () => api.deleteTask('T-1', 'action')],
    [
      'visibility',
      'POST',
      '/api/v1/tasks/T-1:setVisibility',
      { visibility: 'org', principals: [] },
      () => api.setVisibility('T-1', { visibility: 'org', principals: [] }, 'action'),
    ],
    [
      'subscribe',
      'POST',
      '/api/v1/tasks/T-1:subscribe',
      undefined,
      () => api.subscribe('T-1', 'action'),
    ],
    [
      'unsubscribe',
      'POST',
      '/api/v1/tasks/T-1:unsubscribe',
      undefined,
      () => api.unsubscribe('T-1', 'action'),
    ],
    [
      'relation',
      'POST',
      '/api/v1/tasks/T-1/relations',
      { kind: 'blocks', target: 'T-2' },
      () => api.addRelation('T-1', { kind: 'blocks', target: 'T-2' }, 'action'),
    ],
    [
      'remove relation',
      'DELETE',
      '/api/v1/tasks/T-1/relations/r1',
      undefined,
      () => api.removeRelation('T-1', 'r1', 'action'),
    ],
    [
      'remove attachment',
      'DELETE',
      '/api/v1/files/file-1',
      undefined,
      () => api.removeTaskFile('T-1', 'file-1', 'action'),
    ],
    [
      'batch',
      'POST',
      '/api/v1/tasks:batchUpdate',
      { items: [{ key: 'T-1', patch: { status: 'done' } }] },
      () => api.batchUpdate({ items: [{ key: 'T-1', patch: { status: 'done' } }] }, 'action'),
    ],
    [
      'label',
      'POST',
      '/api/v1/tasks/labels',
      { name: 'Checkout' },
      () => api.createLabel({ name: 'Checkout' }, 'action'),
    ],
  ] as const;
  it.each(cases)(
    '%s sends the exact method, path, body and headers',
    async (_name, method, path, body, run) => {
      await run();
      expect(seen).toHaveLength(1);
      expect(seen[0]).toMatchObject({ method, path, body });
      expect(seen[0]?.headers.get('Idempotency-Key')).toBe('action');
      expect(seen[0]?.headers.has('If-Match')).toBe(false);
      if (method === 'PATCH')
        expect(seen[0]?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    },
  );
});
