import { auxQueryOptions } from '@/data/bound-queries';
import type { Paths } from '@wrapt/api-client/client';
import type { PlatformApi } from '@/data/api';

/** The install state is re-read this often while the app is open, and on window focus (PL2). */
export const PLUGIN_AVAILABILITY_POLL_MS = 30_000;

/** Where a plugin stands (`plugins.plugin.state`, ADR-0115). Only `enabled` shows its modules. */
export type PluginState = 'enabled' | 'disabled' | 'maintenance' | 'purged';

/** One row of `GET /api/v1/plugins/availability`: the id and the state, nothing else. */
export interface PluginAvailability {
  id: string;
  state: PluginState;
}

export type PluginAvailabilityList =
  Paths['/api/v1/plugins/availability']['get']['responses'][200]['content']['application/json'];

export const fetchPluginAvailability = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<PluginAvailabilityList>('GET', '/api/v1/plugins/availability', { signal });

/**
 * Key: `['shell','aux','plugin_availability']`. A failed refresh keeps the last data (TanStack
 * keeps `data` on error), and there is no retry: the poll is the retry.
 */
export const pluginAvailabilityQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<PluginAvailabilityList>({
    module: 'shell',
    name: 'plugin_availability',
    fetch: (signal) => fetchPluginAvailability(api, signal),
  }),
  retry: false,
  refetchInterval: PLUGIN_AVAILABILITY_POLL_MS,
  refetchIntervalInBackground: false,
  refetchOnWindowFocus: true,
});
