import type { Paths } from '@wrapt/api-client/client';
import { parseQueryKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions } from '@/data/bound-queries';
import { getDataLayer } from '@/data/current';
import type { DataLayer } from '@/data/layer';

// Indexed through the exported Paths: these are the generated schema DTOs, without copies.
export type InboxPage =
  Paths['/api/v1/inbox/items']['get']['responses'][200]['content']['application/json'];
export type InboxItem = InboxPage['items'][number];
export type InboxClass = InboxItem['class'];
export type Severity = InboxItem['severity'];
export type InboxTab = NonNullable<
  NonNullable<Paths['/api/v1/inbox/items']['get']['parameters']['query']>['tab']
>;
export type InboxCounts =
  Paths['/api/v1/inbox/counts']['get']['responses'][200]['content']['application/json'];
export type BatchBody =
  Paths['/api/v1/inbox/items:batchUpdate']['post']['requestBody']['content']['application/json'];
export type BatchResult =
  Paths['/api/v1/inbox/items:batchUpdate']['post']['responses'][200]['content']['application/json'];
export type BatchAction = BatchBody['action'];
/** Row controls accept forward actions; Undo supplies versioned items through the queue. */
export type ForwardAction = Exclude<BatchAction, 'reopen' | 'unsnooze'>;

export function inboxCountsQuery(api: PlatformApi) {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: 'inbox',
      params: { view: 'counts' },
      fetch: (signal) => api.request<InboxCounts>('GET', '/api/v1/inbox/counts', { signal }),
    }),
    gcTime: 0,
  };
}
export function inboxListQuery(api: PlatformApi, tab: InboxTab, limit = 50) {
  return {
    ...infiniteListQueryOptions({
      module: 'shell',
      collection: 'inbox',
      params: { tab },
      initialPageParam: null as string | null,
      fetch: (cursor, signal) =>
        api.request<InboxPage>('GET', '/api/v1/inbox/items', {
          signal,
          query: { tab, limit, cursor: cursor ?? undefined },
        }),
      getNextPageParam: (page: InboxPage) => page.next_cursor ?? undefined,
    }),
    gcTime: 0,
  };
}
/** D17: read the result to build Undo; no response rows enter any cache. */
export async function batchUpdate(
  api: PlatformApi,
  body: BatchBody,
  idempotencyKey: string,
): Promise<BatchResult> {
  return unwrap(
    await api.request<BatchResult>('POST', '/api/v1/inbox/items:batchUpdate', {
      body,
      idempotencyKey,
    }),
  );
}
export function invalidateInbox(layer: DataLayer = getDataLayer()): Promise<void> {
  return layer.readEpochs.invalidate({
    predicate: ({ queryKey }) => {
      const key = parseQueryKey(queryKey);
      return (
        key?.module === 'shell' &&
        ((key.kind === 'list' && key.collection === 'inbox') ||
          (key.kind === 'aux' && key.name === 'inbox'))
      );
    },
  });
}
