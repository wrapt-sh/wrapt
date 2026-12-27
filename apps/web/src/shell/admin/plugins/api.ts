import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions } from '@/data/bound-queries';

/** `GET /api/v1/plugins`: every installed plugin with its state. */
export type PluginList =
  Paths['/api/v1/plugins']['get']['responses'][200]['content']['application/json'];
/**
 * One plugin. `foundation` is present only when true, `optional` only when non-empty, and
 * `cascade_from` names the foundation whose switch-off also switched this plugin off (cleared by
 * any later change; the server leaves it out rather than sending null).
 */
export type PluginView = PluginList['items'][number];
export type PluginPurgeBody =
  Paths['/api/v1/plugins/{id}:purge']['post']['requestBody']['content']['application/json'];

/** Key: `['shell','aux','admin-plugins']`. Read on screen only, never persisted with the data. */
export const pluginsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<PluginList>({
    module: 'shell',
    name: 'admin-plugins',
    fetch: (signal) => api.request<PluginList>('GET', '/api/v1/plugins', { signal }),
  }),
  gcTime: 0,
});

/** Body of Disable and Remove of a foundation: the enabled dependents the admin saw. */
export interface PluginCascadeBody {
  cascade: { expected: string[] };
}
/** Body of Enable: the requirements to switch on first, and the plugins to bring back. */
export interface PluginEnableBody {
  with_requirements?: string[];
  restore?: string[];
}

/**
 * `POST /api/v1/plugins/{id}:<action>`; a purge carries the typed id as `confirm`. Without a body
 * the change is the plain one, refused while it has enabled dependents or disabled requirements.
 */
export function postPlugin(
  api: PlatformApi,
  action: 'enable',
  id: string,
  idempotencyKey: string,
  body?: PluginEnableBody,
): Promise<PluginView>;
export function postPlugin(
  api: PlatformApi,
  action: 'disable' | 'remove',
  id: string,
  idempotencyKey: string,
  body?: PluginCascadeBody,
): Promise<PluginView>;
export function postPlugin(
  api: PlatformApi,
  action: 'enable' | 'disable',
  id: string,
  idempotencyKey: string,
): Promise<PluginView>;
export function postPlugin(
  api: PlatformApi,
  action: 'purge',
  id: string,
  idempotencyKey: string,
  body: PluginPurgeBody,
): Promise<PluginView>;
export async function postPlugin(
  api: PlatformApi,
  action: 'enable' | 'disable' | 'remove' | 'purge',
  id: string,
  idempotencyKey: string,
  body?: PluginEnableBody | PluginCascadeBody | PluginPurgeBody,
): Promise<PluginView> {
  return unwrap(
    await api.request<PluginView>('POST', `/api/v1/plugins/{id}:${action}`, {
      pathParams: { id },
      idempotencyKey,
      ...(body === undefined ? {} : { body }),
    }),
  );
}

/** `GET /api/v1/plugins/{id}/purge-preview`: what a purge does to the Directory's people and organizations. */
export type PurgePreview =
  Paths['/api/v1/plugins/{id}/purge-preview']['get']['responses'][200]['content']['application/json'];

/** Key: `['shell','aux','plugin-purge-preview',{ id }]`. A failed read is shown as nothing. */
export const purgePreviewQuery = (api: PlatformApi, id: string) => ({
  ...auxQueryOptions<PurgePreview>({
    module: 'shell',
    name: 'plugin-purge-preview',
    params: { id },
    fetch: (signal) =>
      api.request<PurgePreview>('GET', '/api/v1/plugins/{id}/purge-preview', {
        pathParams: { id },
        signal,
      }),
  }),
  gcTime: 0,
  retry: false,
});
