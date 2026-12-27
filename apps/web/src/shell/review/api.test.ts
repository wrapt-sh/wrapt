import { ApiError, auxKey, listKey } from '@wrapt/api-client/query';
import { dehydrate, InfiniteQueryObserver, QueryObserver, hashKey } from '@tanstack/react-query';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { createAppApi, createUnavailableApi, type PlatformApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createMemoryStore } from '@/data/persistence';
import { makeLayer, ok, problem } from '@/test/data-layer';
import {
  classifyDecisionError,
  decide,
  DecisionError,
  invalidateReview,
  listParams,
  proposalListQuery,
  proposalQuery,
  proposalRefetchInterval,
  type Proposal,
  type ProposalAction,
  type ReviewFilters,
} from './api';

const defaults: ReviewFilters = { scope: 'mine', state: 'pending' };
const p: Proposal = {
  id: 'p1',
  key: 'PC-1',
  ref: 'PC-1',
  version: 1,
  class: 'entity_patch',
  kind: 'tasks.edit',
  state: 'pending',
  created_by: 'maya',
  proposer: { type: 'user', user_id: 'maya' },
  reviewers: ['maya'],
  source_ref: 'TH-7',
  target_ref: 'T-1',
  test: false,
  redacted: false,
  created_at: '2026-10-24T08:00:00Z',
  updated_at: '2026-10-24T08:00:00Z',
  expires_at: '2026-11-24T08:00:00Z',
  diff: {
    class: 'entity_patch',
    rows: [
      { field: 'title', label: 'Title', value_type: 'text', before: 'Before', after: 'After' },
    ],
  },
  transitions: [],
};
afterEach(() => {
  setDataLayer(undefined);
});
const apiFor = (data: unknown) =>
  createUnavailableApi({
    request: vi.fn(() => Promise.resolve(ok(data))) as PlatformApi['request'],
  });

describe('review reads', () => {
  it.each<[Partial<ReviewFilters>, Record<string, string>]>([
    [{}, { reviewer: 'me', state: 'pending' }],
    [{ scope: 'all' }, { state: 'pending' }],
    [{ state: 'any' }, { reviewer: 'me' }],
    [{ state: 'failed' }, { reviewer: 'me', state: 'failed' }],
    [{ scope: 'all', state: 'any' }, {}],
    [
      { kind: 'tasks.edit', target: 'T-1', source: 'TH-7', loop: 'L-1' },
      { reviewer: 'me', state: 'pending', kind: 'tasks.edit', target: 'T-1', source: 'TH-7' },
    ],
    [
      { kind: '', target: '', source: '', loop: 'L-1' },
      { reviewer: 'me', state: 'pending' },
    ],
  ])('@SHL-FR-60 maps the URL filters %j exactly once', (filters, expected) => {
    expect(listParams({ ...defaults, ...filters })).toEqual(expected);
  });
  it('@SHL-FR-57 never forwards test or arbitrary URL keys', () => {
    expect(
      listParams({
        ...defaults,
        test: 'true',
        cursor: 'bad',
        limit: 999,
        reviewer: 'someone',
      } as ReviewFilters),
    ).toEqual({ reviewer: 'me', state: 'pending' });
  });
  it('@SHL-FR-60 uses factory keys, signals, no retained data, and next_cursor pages', async () => {
    const { layer, queryClient } = makeLayer();
    const api = apiFor({ items: [], next_cursor: 'next' });
    const list = proposalListQuery(api, defaults, 200),
      detail = proposalQuery(api, 'PC-1');
    expect(list.queryKey).toEqual([
      'shell',
      'list',
      'proposals',
      { reviewer: 'me', state: 'pending' },
    ]);
    expect(detail.queryKey).toEqual(['shell', 'aux', 'proposal', { key: 'PC-1' }]);
    expect(list.gcTime).toBe(0);
    expect(detail.gcTime).toBe(0);
    const observer = new InfiniteQueryObserver(queryClient, list);
    const off = observer.subscribe(() => undefined);
    await observer.refetch();
    await observer.fetchNextPage();
    expect(observer.getCurrentResult().data?.pages).toHaveLength(2);
    expect(api.request).toHaveBeenLastCalledWith('GET', '/api/v1/review/proposals', {
      signal: expect.any(AbortSignal) as unknown,
      query: { reviewer: 'me', state: 'pending', limit: 200, cursor: 'next' },
    });
    expect(list.getNextPageParam({ items: [], next_cursor: null })).toBeUndefined();
    const d = new QueryObserver(queryClient, detail);
    const offDetail = d.subscribe(() => undefined);
    await d.refetch();
    expect(api.request).toHaveBeenLastCalledWith('GET', '/api/v1/review/proposals/{key}', {
      signal: expect.any(AbortSignal) as unknown,
      pathParams: { key: 'PC-1' },
    });
    off();
    offDetail();
    await vi.waitFor(() => {
      expect(queryClient.getQueryCache().getAll()).toHaveLength(0);
    });
    layer.dispose();
    queryClient.clear();
  });
  it('@SHL-FR-60 preserves the aux detail after a same-version list row and persists neither read', async () => {
    const { layer, queryClient, coverage } = makeLayer({
      persist: {
        store: createMemoryStore(),
        release: 'r1',
        userId: 'maya',
        persistKeys: () => [],
        isGuest: () => false,
      },
    });
    coverage.topicMap = () => ['user:me'];
    coverage.cover('user:me');
    const api = createUnavailableApi({
      request: vi.fn((_method, path) =>
        Promise.resolve(
          ok(
            path === '/api/v1/review/proposals'
              ? { items: [{ ...p, diff: null, transitions: null }], next_cursor: null }
              : p,
          ),
        ),
      ) as PlatformApi['request'],
    });
    const detail = proposalQuery(api, 'PC-1'),
      list = proposalListQuery(api, defaults);
    await queryClient.query(detail);
    await queryClient.infiniteQuery(list);
    expect(queryClient.getQueryData<Proposal>(detail.queryKey)?.diff).toEqual(p.diff);
    expect(queryClient.getQueryData<Proposal>(detail.queryKey)?.transitions).toEqual([]);
    const persistence = layer.persistence;
    expect(persistence).toBeDefined();
    expect(persistence?.isEligible(detail.queryKey)).toBe(true);
    expect(persistence?.isEligible(list.queryKey)).toBe(false);
    for (const key of [detail.queryKey, list.queryKey]) {
      const query = queryClient.getQueryCache().find({ queryKey: key });
      expect(query && persistence?.shouldDehydrateQuery(query)).toBe(false);
    }
    expect(dehydrate(queryClient, persistence?.persistOptions.dehydrateOptions).queries).toEqual(
      [],
    );
    layer.dispose();
    queryClient.clear();
  });
  it('@SHL-FR-62 polls only unfinished operations or approved proposals', () => {
    for (const op of ['apply', 'retry', 'revert'])
      expect(proposalRefetchInterval({ ...p, op })).toBe(3000);
    expect(proposalRefetchInterval({ ...p, state: 'approved' })).toBe(3000);
    expect(proposalRefetchInterval(p)).toBe(false);
    expect(proposalRefetchInterval({ ...p, state: 'failed', op: null })).toBe(false);
  });
  it('@SHL-FR-60 invalidates review and Inbox reads through epochs and leaves other modules alone', async () => {
    const { layer, queryClient } = makeLayer();
    const keys = [
      listKey('shell', 'proposals', {}),
      auxKey('shell', 'proposal', { key: 'PC-1' }),
      listKey('shell', 'inbox', {}),
      auxKey('shell', 'inbox', { view: 'counts' }),
      listKey('shell', 'comments', {}),
      listKey('tasks', 'proposals', {}),
    ];
    for (const key of keys) queryClient.setQueryData(key, {});
    await invalidateReview();
    for (const [i, key] of keys.entries()) {
      expect(queryClient.getQueryState(key)?.isInvalidated).toBe(i < 4);
      expect(layer.readEpochs.current(hashKey(key))).toBe(i < 4 ? 1 : 0);
    }
    layer.dispose();
    queryClient.clear();
  });
});

describe('review decisions', () => {
  it.each<ProposalAction>(['approve', 'reject', 'retry', 'revert'])(
    '@SHL-FR-62 sends %s with the quoted version, given key and body and reads the ETag',
    async (action) => {
      const fetcher = vi.fn<(request: RequestInfo | URL) => Promise<Response>>(() =>
        Promise.resolve(
          new Response(JSON.stringify(p), {
            headers: { 'Content-Type': 'application/json', ETag: '"17"' },
          }),
        ),
      );
      const api = createAppApi({
        release: 'test',
        baseUrl: 'https://wrapt.example',
        fetch: fetcher,
      });
      const body = action === 'reject' ? { reason_code: 'wrong', note: 'Why' } : { note: 'Why' };
      expect(
        await decide(api, 'PC-1', action, { body, version: 3, idempotencyKey: 'stable' }),
      ).toEqual({ proposal: p, etag: 17 });
      const sent = fetcher.mock.calls[0]?.[0] as Request | undefined;
      expect(sent?.method).toBe('POST');
      expect(sent?.url).toBe(`https://wrapt.example/api/v1/review/proposals/PC-1:${action}`);
      expect(sent?.headers.get('If-Match')).toBe('"3"');
      expect(sent?.headers.get('Idempotency-Key')).toBe('stable');
      expect(await sent?.json()).toEqual(body);
    },
  );
  it.each([null, 'W/"3"', '3', '"NaN"'])(
    '@SHL-FR-62 ignores a non-numeric strong ETag %s',
    async (tag) => {
      const result = ok(p);
      if (tag) result.response.headers.set('ETag', tag);
      const api = createUnavailableApi({
        request: (() => Promise.resolve(result)) as PlatformApi['request'],
      });
      expect(
        (await decide(api, 'PC-1', 'approve', { body: {}, version: 1, idempotencyKey: 'k' })).etag,
      ).toBeUndefined();
    },
  );
  it('@SHL-FR-63 carries both the problem current and the bumped ETag on stale errors', async () => {
    const current = { version: 8, fields: { title: 'Current' } };
    const result = problem(409, 'proposal_stale', { current });
    result.response.headers.set('ETag', '"4"');
    const api = createUnavailableApi({
      request: () => Promise.resolve(result),
    });
    const error = await decide(api, 'PC-1', 'approve', {
      body: {},
      version: 3,
      idempotencyKey: 'k',
    }).catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect(error).toBeInstanceOf(DecisionError);
    expect(classifyDecisionError(error)).toEqual({
      kind: 'stale',
      current,
      currentFields: current.fields,
      currentVersion: 8,
      recoveryVersion: 4,
    });
  });
  it.each([
    [409, 'proposal_stale', 'stale'],
    [409, 'revert_conflict', 'revert_conflict'],
    [412, 'version_conflict', 'version_conflict'],
    [409, 'conflict', 'conflict'],
    [409, 'mail_not_enabled', 'mail_not_enabled'],
    [403, 'forbidden', 'forbidden'],
    [404, 'not_found', 'not_found'],
    [422, 'validation_failed', 'validation'],
    [429, 'rate_limited', 'retryable'],
    [500, 'internal', 'retryable'],
    [503, 'unavailable', 'retryable'],
  ])('@SHL-FR-62 classifies %s %s', async (status, code, kind) => {
    const result = problem(status, code, { detail: 'Detail', current: { unexpected: 'shape' } });
    const api = createUnavailableApi({
      request: () => Promise.resolve(result),
    });
    const error = await decide(api, 'PC-1', 'approve', {
      body: {},
      version: 1,
      idempotencyKey: 'k',
    }).catch((e: unknown) => e);
    expect(classifyDecisionError(error)).toEqual(
      kind === 'stale' || kind === 'revert_conflict'
        ? { kind, current: { unexpected: 'shape' } }
        : kind === 'validation'
          ? { kind, detail: 'Detail' }
          : { kind },
    );
  });
  it.each([
    ['mail_not_enabled', 'mail_not_enabled'],
    ['reconnect_needed', 'mail_not_enabled'],
    ['retry_refused', 'retry_refused'],
    ['in_flight', 'conflict'],
  ])('reads the problem reason %s of a 409 conflict as %s (ADR-0004)', async (reason, kind) => {
    const api = createUnavailableApi({
      request: () => Promise.resolve(problem(409, 'conflict', { reason })),
    });
    const error = await decide(api, 'PC-1', 'approve', {
      body: {},
      version: 1,
      idempotencyKey: 'k',
    }).catch((e: unknown) => e);
    expect(classifyDecisionError(error)).toEqual({ kind });
  });
  it('@SHL-FR-64 exposes validated revert-conflict fields without implying a rebase', async () => {
    const result = problem(409, 'revert_conflict', {
      current: { version: 5, fields: { title: 'Now' } },
    });
    const api = createUnavailableApi({
      request: () => Promise.resolve(result),
    });
    const e = await decide(api, 'PC-1', 'revert', {
      body: {},
      version: 1,
      idempotencyKey: 'k',
    }).catch((e: unknown) => e);
    expect(classifyDecisionError(e)).toEqual({
      kind: 'revert_conflict',
      current: { version: 5, fields: { title: 'Now' } },
      currentFields: { title: 'Now' },
    });
  });
  it('@SHL-FR-62 classifies network failures and write-guard errors', async () => {
    for (const e of [
      new TypeError('Failed to fetch'),
      new ApiError({ kind: 'network', status: 0 }),
    ]) {
      const api = createUnavailableApi({ request: () => Promise.reject(e) });
      const error = await decide(api, 'PC-1', 'approve', {
        body: {},
        version: 1,
        idempotencyKey: 'k',
      }).catch((e: unknown) => e);
      expect(classifyDecisionError(error)).toEqual({ kind: 'retryable' });
    }
    expect(classifyDecisionError(ApiError.offline())).toEqual({ kind: 'blocked' });
    expect(classifyDecisionError(ApiError.maintenance())).toEqual({ kind: 'blocked' });
  });
});
