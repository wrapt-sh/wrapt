import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions } from '@/data/bound-queries';
import type { QueryOptionsOf, InfiniteListQueryOptionsOf } from '@/data/queries';

type ReadPath =
  | '/api/v1/admin/settings'
  | '/api/v1/admin/settings/{key}'
  | '/api/v1/admin/events/consumers'
  | '/api/v1/admin/events/dead-letters'
  | '/api/v1/admin/queues'
  | '/api/v1/admin/jobs'
  | '/api/v1/admin/jobs/{id}'
  | '/api/v1/admin/workflows'
  | '/api/v1/admin/workflows/{id}'
  | '/api/v1/admin/search/kinds';
type JsonResponse<T> = T extends { content: { 'application/json': infer R } } ? R : never;
export type ReadResult<P extends ReadPath> = JsonResponse<Paths[P]['get']['responses'][200]>;
export type Setting = ReadResult<'/api/v1/admin/settings/{key}'>;
export type Consumer = ReadResult<'/api/v1/admin/events/consumers'>['items'][number];
export type DeadLetter = ReadResult<'/api/v1/admin/events/dead-letters'>['items'][number];
export type Queue = ReadResult<'/api/v1/admin/queues'>['items'][number];
export type Job = ReadResult<'/api/v1/admin/jobs/{id}'>;
export type Workflow = ReadResult<'/api/v1/admin/workflows/{id}'>;
export type ReindexBody =
  Paths['/api/v1/admin/search:reindex']['post']['requestBody']['content']['application/json'];
export type ReindexAccepted =
  Paths['/api/v1/admin/search:reindex']['post']['responses'][202]['content']['application/json'];

type PostPath =
  | '/api/v1/admin/events/consumers/{name}:unblock'
  | '/api/v1/admin/events/consumers/{name}:replay'
  | '/api/v1/admin/events/consumers/{name}:reset'
  | '/api/v1/admin/events/dead-letters/{id}:retry'
  | '/api/v1/admin/events/dead-letters/{id}:skip'
  | '/api/v1/admin/queues/{name}:pause'
  | '/api/v1/admin/queues/{name}:resume'
  | '/api/v1/admin/jobs/{id}:retry'
  | '/api/v1/admin/jobs/{id}:cancel'
  | '/api/v1/admin/workflows/{id}:cancel'
  | '/api/v1/admin/search:reindex';
type PostBody<P extends PostPath> = Paths[P]['post'] extends {
  requestBody: { content: { 'application/json': infer B } };
}
  ? B
  : never;
type PostResult<P extends PostPath> = Paths[P]['post']['responses'] extends { 200: infer R }
  ? JsonResponse<R>
  : Paths[P]['post']['responses'] extends { 202: infer R }
    ? JsonResponse<R>
    : never;

/** System reads use the shell's scoped query factories and never persist operational data. */
export function systemQuery<P extends ReadPath>(
  api: PlatformApi,
  path: P,
  pathParams: Record<string, string> = {},
  query: Record<string, string | undefined> = {},
): QueryOptionsOf<readonly unknown[], ReadResult<P>> & { gcTime: number } {
  return {
    ...auxQueryOptions({
      module: 'shell',
      name: `admin-system${path}`,
      params: { ...pathParams, ...query },
      fetch: (signal) => api.request<ReadResult<P>>('GET', path, { signal, pathParams, query }),
    }),
    gcTime: 0,
  };
}

export function systemPageQuery<
  P extends '/api/v1/admin/jobs' | '/api/v1/admin/events/dead-letters',
>(
  api: PlatformApi,
  path: P,
  query: Record<string, string | undefined>,
): InfiniteListQueryOptionsOf<ReadResult<P>, string | null> & { gcTime: number } {
  return {
    ...infiniteListQueryOptions({
      module: 'shell',
      collection: `admin-system${path}`,
      params: query,
      initialPageParam: null as string | null,
      fetch: (cursor, signal) =>
        api.request<ReadResult<P>>('GET', path, {
          signal,
          query: { ...query, limit: 50, cursor: cursor ?? undefined },
        }),
      getNextPageParam: (page: ReadResult<P>) => page.next_cursor ?? undefined,
    }),
    gcTime: 0,
  };
}

export async function postSystem<P extends PostPath>(
  api: PlatformApi,
  path: P,
  pathParams: Record<string, string>,
  idempotencyKey: string,
  body?: PostBody<P>,
): Promise<PostResult<P>> {
  return unwrap(
    await api.request<PostResult<P>>('POST', path, {
      pathParams,
      idempotencyKey,
      ...(body === undefined ? {} : { body }),
    }),
  );
}

export async function patchSetting(
  api: PlatformApi,
  setting: Setting,
  value: unknown,
  idempotencyKey: string,
): Promise<Setting> {
  const body: Paths['/api/v1/admin/settings/{key}']['patch']['requestBody']['content']['application/merge-patch+json'] =
    { value };
  return unwrap(
    await api.request<Setting>('PATCH', '/api/v1/admin/settings/{key}', {
      pathParams: { key: setting.key },
      body,
      ifMatch: `"${String(setting.version)}"`,
      contentType: 'application/merge-patch+json',
      idempotencyKey,
    }),
  );
}
