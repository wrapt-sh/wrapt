import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, infiniteListQueryOptions } from '@/data/bound-queries';
import type { InfiniteListQueryOptionsOf } from '@/data/queries';
import type { PluginView } from './api';

/** `GET /api/v1/plugins/{id}/service`: health, endpoint and what the approved manifest declares. */
export type ServiceView =
  Paths['/api/v1/plugins/{id}/service']['get']['responses'][200]['content']['application/json'];
/** `GET /api/v1/plugins/{id}/deliveries`. */
export type DeliveryPage =
  Paths['/api/v1/plugins/{id}/deliveries']['get']['responses'][200]['content']['application/json'];
export type DeliveryView = DeliveryPage['items'][number];
/** `POST /api/v1/plugins/{id}:refreshTools`. */
export type ServiceToolsView =
  Paths['/api/v1/plugins/{id}:refreshTools']['post']['responses'][200]['content']['application/json'];
/** The token and signing secret `POST /api/v1/plugins/{id}:rotateCredentials` answers, once. */
export type ServiceCredentials = NonNullable<PluginView['credentials']>;

/** Key: `['shell','aux','admin-plugin-service',{id}]`. Read on screen only, never persisted. */
export const serviceQuery = (api: PlatformApi, id: string) => ({
  ...auxQueryOptions<ServiceView>({
    module: 'shell',
    name: 'admin-plugin-service',
    params: { id },
    fetch: (signal) =>
      api.request<ServiceView>('GET', '/api/v1/plugins/{id}/service', {
        signal,
        pathParams: { id },
      }),
  }),
  gcTime: 0,
});

/** The key prefix of every deliveries list, for invalidation after a retry. */
export const DELIVERIES_KEY = ['shell', 'list', 'admin-plugin-deliveries'] as const;

/** The page size the screen asks for; the server clamps a missing limit to one row. */
export const DELIVERIES_PAGE_SIZE = 50;

/**
 * Key: `['shell','list','admin-plugin-deliveries',{id,status}]`; `status` absent means all. Pages
 * are followed with `next_cursor`; they are read on screen only, never persisted.
 */
export const deliveriesQuery = (
  api: PlatformApi,
  id: string,
  status: string | undefined,
): InfiniteListQueryOptionsOf<DeliveryPage, string | null> & { gcTime: number } => ({
  ...infiniteListQueryOptions({
    module: 'shell',
    collection: 'admin-plugin-deliveries',
    params: { id, status: status ?? null },
    initialPageParam: null as string | null,
    fetch: (cursor, signal) =>
      api.request<DeliveryPage>('GET', '/api/v1/plugins/{id}/deliveries', {
        signal,
        pathParams: { id },
        query: { status, limit: DELIVERIES_PAGE_SIZE, cursor: cursor ?? undefined },
      }),
    getNextPageParam: (page: DeliveryPage) => page.next_cursor ?? undefined,
  }),
  gcTime: 0,
});

/**
 * Replaces the token and the signing secret. The answer is the only time they are readable: the
 * caller keeps them in component state and drops them when the dialog closes.
 */
export async function rotateCredentials(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<ServiceCredentials | null> {
  const plugin = unwrap(
    await api.request<PluginView>('POST', '/api/v1/plugins/{id}:rotateCredentials', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
  return plugin.credentials ?? null;
}

/** Asks the service for its tools again; the answer lists the tools now offered and the warnings. */
export async function refreshTools(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<ServiceToolsView> {
  return unwrap(
    await api.request<ServiceToolsView>('POST', '/api/v1/plugins/{id}:refreshTools', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

/** Puts a dead delivery back in the queue. */
export async function retryDelivery(
  api: PlatformApi,
  id: string,
  delivery: string,
  idempotencyKey: string,
): Promise<DeliveryView> {
  return unwrap(
    await api.request<DeliveryView>('POST', '/api/v1/plugins/{id}/deliveries/{delivery}:retry', {
      pathParams: { id, delivery },
      idempotencyKey,
    }),
  );
}
