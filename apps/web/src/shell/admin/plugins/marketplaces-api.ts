import type { Paths } from '@wrapt/api-client/client';
import { auxKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, invalidateQueries } from '@/data/bound-queries';
import { pluginAvailabilityQuery } from '@/shell/plugins/queries';
import { pluginsQuery } from './api';

/** `GET /api/v1/marketplaces`: every marketplace that was not removed, first-party first. */
export type MarketplaceList =
  Paths['/api/v1/marketplaces']['get']['responses'][200]['content']['application/json'];
export type MarketplaceView = MarketplaceList['items'][number];
export type MarketplaceTrust = MarketplaceView['trust'];
/** Why the last check did not work. */
export type MarketplaceProblem = NonNullable<NonNullable<MarketplaceView['last_check']>['problem']>;
export type MarketplaceKey = MarketplaceView['keys'][number];
/** `GET /api/v1/marketplaces/{id}/plugins`. */
export type MarketplacePluginList =
  Paths['/api/v1/marketplaces/{id}/plugins']['get']['responses'][200]['content']['application/json'];
export type MarketplacePlugin = MarketplacePluginList['items'][number];
/** A plugin, or one version of it, that this Wrapt cannot read. */
export type MarketplaceLeftOut = MarketplacePluginList['left_out'][number];
export type MarketplaceVersion = MarketplacePlugin['versions'][number];
/** `GET /api/v1/marketplaces/{id}/pending-builds`: build requests that wait for an admin. */
export type PendingBuildList =
  Paths['/api/v1/marketplaces/{id}/pending-builds']['get']['responses'][200]['content']['application/json'];
export type PendingBuild = PendingBuildList['items'][number];
/** `GET /api/v1/marketplaces/{id}/usage`: what still uses a marketplace (the remove pre-check). */
export type MarketplaceUsage =
  Paths['/api/v1/marketplaces/{id}/usage']['get']['responses'][200]['content']['application/json'];
export type UsageBlocker = MarketplaceUsage['plugins'][number];
export type MarketplacePreview =
  Paths['/api/v1/marketplaces:preview']['post']['responses'][200]['content']['application/json'];
export type MarketplaceSourceBody =
  Paths['/api/v1/marketplaces:preview']['post']['requestBody']['content']['application/json'];
export type MarketplaceAddBody =
  Paths['/api/v1/marketplaces']['post']['requestBody']['content']['application/json'];
export type MarketplaceRefreshBody =
  Paths['/api/v1/marketplaces/{id}:refresh']['post']['requestBody']['content']['application/json'];
export type InstallPlan =
  Paths['/api/v1/plugins:plan']['post']['responses'][200]['content']['application/json'];
export type InstallOutcome =
  Paths['/api/v1/plugins:install']['post']['responses'][200]['content']['application/json'];
export type PlanBody =
  Paths['/api/v1/plugins:plan']['post']['requestBody']['content']['application/json'];
export type InstallBody =
  Paths['/api/v1/plugins:install']['post']['requestBody']['content']['application/json'];
export type UpgradeBody =
  Paths['/api/v1/plugins/{id}:upgrade']['post']['requestBody']['content']['application/json'];

/**
 * Key: `['shell','aux','admin-marketplaces']`. Read only while the Marketplaces tab is open, never
 * persisted with the data.
 */
export const marketplacesQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MarketplaceList>({
    module: 'shell',
    name: 'admin-marketplaces',
    fetch: (signal) => api.request<MarketplaceList>('GET', '/api/v1/marketplaces', { signal }),
  }),
  gcTime: 0,
});

/** Key: `['shell','aux','admin-marketplace-plugins',{id}]`: the stored index's plugins. */
export const marketplacePluginsQuery = (api: PlatformApi, id: string) => ({
  ...auxQueryOptions<MarketplacePluginList>({
    module: 'shell',
    name: 'admin-marketplace-plugins',
    params: { id },
    fetch: (signal) =>
      api.request<MarketplacePluginList>('GET', '/api/v1/marketplaces/{id}/plugins', {
        signal,
        pathParams: { id },
      }),
  }),
  gcTime: 0,
});

/**
 * Key: `['shell','aux','admin-marketplace-pending-builds',{id}]`: the build requests of one
 * marketplace, read from the server so they survive a reload.
 */
export const marketplacePendingBuildsQuery = (api: PlatformApi, id: string) => ({
  ...auxQueryOptions<PendingBuildList>({
    module: 'shell',
    name: 'admin-marketplace-pending-builds',
    params: { id },
    fetch: (signal) =>
      api.request<PendingBuildList>('GET', '/api/v1/marketplaces/{id}/pending-builds', {
        signal,
        pathParams: { id },
      }),
  }),
  gcTime: 0,
});

/** Key: `['shell','aux','admin-marketplace-usage',{id}]`: read when the remove dialog opens. */
export const marketplaceUsageQuery = (api: PlatformApi, id: string) => ({
  ...auxQueryOptions<MarketplaceUsage>({
    module: 'shell',
    name: 'admin-marketplace-usage',
    params: { id },
    fetch: (signal) =>
      api.request<MarketplaceUsage>('GET', '/api/v1/marketplaces/{id}/usage', {
        signal,
        pathParams: { id },
      }),
  }),
  gcTime: 0,
  // The dialog has its own Retry: a failed check is shown, never retried behind its back.
  retry: false,
});

/** Key: `['shell','aux','admin-plugin-plan',{...body}]`: what installing a version would do. */
export const planQuery = (api: PlatformApi, body: PlanBody) => ({
  ...auxQueryOptions<InstallPlan>({
    module: 'shell',
    name: 'admin-plugin-plan',
    params: body,
    fetch: (signal) => api.request<InstallPlan>('POST', '/api/v1/plugins:plan', { signal, body }),
  }),
  gcTime: 0,
  retry: false,
  // A plan fetches and verifies on the server: read it once per version, never on focus.
  staleTime: Infinity,
  refetchOnWindowFocus: false,
});

/** `POST /api/v1/marketplaces:preview`: reads the index, stores nothing. */
export async function previewMarketplace(
  api: PlatformApi,
  body: MarketplaceSourceBody,
  idempotencyKey: string,
): Promise<MarketplacePreview> {
  return unwrap(
    await api.request<MarketplacePreview>('POST', '/api/v1/marketplaces:preview', {
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/marketplaces`: adds it with the approved fingerprints or `accept_unsigned`. */
export async function addMarketplace(
  api: PlatformApi,
  body: MarketplaceAddBody,
  idempotencyKey: string,
): Promise<MarketplaceView> {
  return unwrap(
    await api.request<MarketplaceView>('POST', '/api/v1/marketplaces', { body, idempotencyKey }),
  );
}

/** `POST /api/v1/marketplaces/{id}:refresh`; the body carries the new fingerprints once approved. */
export async function refreshMarketplace(
  api: PlatformApi,
  id: string,
  body: MarketplaceRefreshBody,
  idempotencyKey: string,
): Promise<MarketplaceView> {
  return unwrap(
    await api.request<MarketplaceView>('POST', '/api/v1/marketplaces/{id}:refresh', {
      pathParams: { id },
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/marketplaces/{id}:remove` (204). */
export async function removeMarketplace(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<void> {
  unwrap(
    await api.request<undefined>('POST', '/api/v1/marketplaces/{id}:remove', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/plugins:plan`, as a one-shot call (the drawer reads it through `planQuery`). */
export async function planInstall(
  api: PlatformApi,
  body: PlanBody,
  idempotencyKey: string,
): Promise<InstallPlan> {
  return unwrap(
    await api.request<InstallPlan>('POST', '/api/v1/plugins:plan', { body, idempotencyKey }),
  );
}

/** `POST /api/v1/plugins:install`; `approve` is the reviewed `plan_digest`. */
export async function installPlugin(
  api: PlatformApi,
  body: InstallBody,
  idempotencyKey: string,
): Promise<InstallOutcome> {
  return unwrap(
    await api.request<InstallOutcome>('POST', '/api/v1/plugins:install', {
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/plugins/{id}:upgrade`. */
export async function upgradePlugin(
  api: PlatformApi,
  id: string,
  body: UpgradeBody,
  idempotencyKey: string,
): Promise<InstallOutcome> {
  return unwrap(
    await api.request<InstallOutcome>('POST', '/api/v1/plugins/{id}:upgrade', {
      pathParams: { id },
      body,
      idempotencyKey,
    }),
  );
}

/** What a settled marketplace or install change leaves stale, read again through the epochs. */
export function refreshAfterMarketplaceChange(api: PlatformApi): void {
  void invalidateQueries({ queryKey: marketplacesQuery(api).queryKey });
  void invalidateQueries({ queryKey: auxKey('shell', 'admin-marketplace-plugins') });
  void invalidateQueries({ queryKey: auxKey('shell', 'admin-marketplace-pending-builds') });
  void invalidateQueries({ queryKey: auxKey('shell', 'admin-marketplace-usage') });
  void invalidateQueries({ queryKey: pluginsQuery(api).queryKey });
  void invalidateQueries({ queryKey: pluginAvailabilityQuery(api).queryKey });
}
