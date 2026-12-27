import type { Me, Page, PatSummary, Preferences, SessionSummary } from '@wrapt/api-client/platform';
import type { Paths } from '@wrapt/api-client/client';
import { auxKey } from '@wrapt/api-client/query';
import type { QueryClient } from '@tanstack/react-query';
import { auxQueryOptions, listQueryOptions } from '@/data/bound-queries';
import type { PlatformApi } from '@/data/api';
import { getDataLayer } from '@/data/current';

export const preferencesQuery = (api: PlatformApi) =>
  auxQueryOptions({
    module: 'shell',
    name: 'preferences',
    fetch: (signal) => api.request<Preferences>('GET', '/api/v1/me/preferences', { signal }),
  });

/** Own-preferences responses are shared by Settings and account-menu theme saves. */
export function setPreferencesQueryData(
  preferences: Preferences,
  queryClient: QueryClient = getDataLayer().queryClient,
): void {
  queryClient.setQueryData(auxKey('shell', 'preferences'), preferences);
}

/**
 * The shell's own reads (plan D23: the `shell` scope), built with the factories. Keys:
 * `['shell','aux','me']`, `['shell','list','sessions']`, `['shell','list','tokens']`.
 */
export const meQuery = (api: PlatformApi) =>
  auxQueryOptions<Me>({
    module: 'shell',
    name: 'me',
    fetch: (signal) => api.request<Me>('GET', '/api/v1/me', { signal }),
  });

export const sessionsQuery = (api: PlatformApi) =>
  listQueryOptions<Page<SessionSummary>>({
    module: 'shell',
    collection: 'sessions',
    fetch: (signal) => api.request<Page<SessionSummary>>('GET', '/api/v1/me/sessions', { signal }),
  });

export const tokensQuery = (api: PlatformApi) =>
  listQueryOptions<Page<PatSummary>>({
    module: 'shell',
    collection: 'tokens',
    fetch: (signal) => api.request<Page<PatSummary>>('GET', '/api/v1/me/tokens', { signal }),
  });

export type PushConfig =
  Paths['/api/v1/me/push-config']['get']['responses'][200]['content']['application/json'];

/** The instance's public push key and the person's push title setting (OS3f). */
export const pushConfigQuery = (api: PlatformApi) =>
  auxQueryOptions<PushConfig>({
    module: 'shell',
    name: 'push-config',
    fetch: (signal) => api.request<PushConfig>('GET', '/api/v1/me/push-config', { signal }),
  });

export function setPushConfigQueryData(
  config: PushConfig,
  queryClient: QueryClient = getDataLayer().queryClient,
): void {
  queryClient.setQueryData(auxKey('shell', 'push-config'), config);
}
