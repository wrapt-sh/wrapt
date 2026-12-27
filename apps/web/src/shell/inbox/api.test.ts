import { InfiniteQueryObserver, QueryObserver } from '@tanstack/react-query';
import { auxKey, listKey } from '@wrapt/api-client/query';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  createUnavailableApi,
  type HttpMethod,
  type PlatformPath,
  type RequestOptions,
} from '@/data/api';
import { setDataLayer } from '@/data/current';
import { makeLayer, ok } from '@/test/data-layer';
import { batchUpdate, inboxCountsQuery, inboxListQuery, invalidateInbox } from './api';

afterEach(() => {
  setDataLayer(undefined);
});
describe('Inbox queries @SHL-FR-50 @SHL-FR-56', () => {
  it('uses factories and signals, pages by cursor, and collects unobserved data immediately', async () => {
    const { queryClient, layer } = makeLayer();
    const request = vi.fn((_method: HttpMethod, path: PlatformPath, options?: RequestOptions) =>
      Promise.resolve(
        ok(
          path === '/api/v1/inbox/counts'
            ? { all: 0, needs_action: 0, mentions: 0, review: 0, done: 0, snoozed: 0, unread: 0 }
            : { items: [], next_cursor: options?.query?.cursor === undefined ? 'next' : null },
        ),
      ),
    );
    const api = createUnavailableApi({
      request: request as ReturnType<typeof createUnavailableApi>['request'],
    });
    const counts = inboxCountsQuery(api),
      list = inboxListQuery(api, 'all', 200);
    expect(counts.queryKey).toEqual(auxKey('shell', 'inbox', { view: 'counts' }));
    expect(list.queryKey).toEqual(listKey('shell', 'inbox', { tab: 'all' }));
    expect(counts.gcTime).toBe(0);
    expect(list.gcTime).toBe(0);
    const observer = new InfiniteQueryObserver(queryClient, list);
    const off = observer.subscribe(() => undefined);
    await observer.refetch();
    await observer.fetchNextPage();
    expect(observer.getCurrentResult().data?.pages).toHaveLength(2);
    expect(request.mock.calls.at(-1)?.[2]?.signal).toBeInstanceOf(AbortSignal);
    expect(request.mock.calls.at(-1)?.[2]?.query).toEqual({
      tab: 'all',
      limit: 200,
      cursor: 'next',
    });
    const countObserver = new QueryObserver(queryClient, counts);
    const offCounts = countObserver.subscribe(() => undefined);
    await countObserver.refetch();
    off();
    offCounts();
    await vi.waitFor(() => {
      expect(queryClient.getQueryCache().getAll()).toHaveLength(0);
    });
    layer.dispose();
    queryClient.clear();
  });

  it('invalidates only shell Inbox lists and counters through read epochs; batches cache nothing', async () => {
    const { queryClient, layer } = makeLayer();
    const api = createUnavailableApi({
      request: vi.fn(() => Promise.resolve(ok({ items: [{ id: 'response-only' }] }))) as ReturnType<
        typeof createUnavailableApi
      >['request'],
    });
    const inbox = listKey('shell', 'inbox', { tab: 'all' }),
      counts = auxKey('shell', 'inbox', { view: 'counts' }),
      other = listKey('shell', 'comments', { subject: 'T-1' });
    for (const key of [inbox, counts, other]) queryClient.setQueryData(key, { items: [] });
    const before = queryClient.getQueryData(inbox);
    await batchUpdate(api, { ids: ['id'], action: 'done' }, 'stable');
    expect(queryClient.getQueryData(inbox)).toBe(before);
    expect(api.request).toHaveBeenCalledWith('POST', '/api/v1/inbox/items:batchUpdate', {
      body: { ids: ['id'], action: 'done' },
      idempotencyKey: 'stable',
    });
    await invalidateInbox();
    expect(queryClient.getQueryState(inbox)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(counts)?.isInvalidated).toBe(true);
    expect(queryClient.getQueryState(other)?.isInvalidated).toBe(false);
    layer.dispose();
    queryClient.clear();
  });
});
