import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { listQueryOptions } from '@/data/bound-queries';
import { getDataLayer } from '@/data/current';

type ViewDto =
  Paths['/api/v1/views']['get']['responses'][200]['content']['application/json']['items'][number];
/** The generated schema leaves the two JSON objects opaque. */
export type SavedView = Omit<ViewDto, 'query' | 'layout'> & {
  query: Record<string, unknown>;
  layout: Record<string, unknown>;
};
export function viewsQuery(api: PlatformApi, collection: string) {
  return listQueryOptions({
    module: 'shell',
    collection: 'views',
    params: { collection },
    fetch: (signal) =>
      api.request<{ items: SavedView[]; next_cursor: string | null }>('GET', '/api/v1/views', {
        signal,
        query: { collection },
      }),
  });
}
export async function saveView(
  api: PlatformApi,
  body: { collection: string; name: string; shared: boolean; query: object; layout: object },
  key: string,
) {
  unwrap(await api.request('POST', '/api/v1/views', { body, idempotencyKey: key }));
}
export async function renameView(api: PlatformApi, view: SavedView, name: string, key: string) {
  unwrap(
    await api.request('PATCH', '/api/v1/views/{id}', {
      pathParams: { id: view.id },
      body: { name },
      ifMatch: `"${String(view.version)}"`,
      idempotencyKey: key,
    }),
  );
}
export async function deleteView(api: PlatformApi, view: SavedView, key: string) {
  unwrap(
    await api.request('DELETE', '/api/v1/views/{id}', {
      pathParams: { id: view.id },
      ifMatch: `"${String(view.version)}"`,
      idempotencyKey: key,
    }),
  );
}
export function invalidateViews(api: PlatformApi, collection: string) {
  return getDataLayer().readEpochs.invalidate({
    queryKey: viewsQuery(api, collection).queryKey,
    exact: true,
  });
}
