import { auxQueryOptions } from '@/data/bound-queries';
import type { PlatformApi } from '@/data/api';
import { fetchCatalog, fetchConnections, type CatalogEntry, type Connection } from './api';

/** The connections are re-read while the screen is open and the tab visible (plan D6b). */
export const CONNECTIONS_POLL_MS = 30_000;

/** Keys: `['shell','aux','integrations_catalog']` and `['shell','aux','integrations_connections']`. */
export const catalogQuery = (api: PlatformApi) =>
  auxQueryOptions<CatalogEntry[]>({
    module: 'shell',
    name: 'integrations_catalog',
    fetch: (signal) => fetchCatalog(api, signal),
  });

export const connectionsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<Connection[]>({
    module: 'shell',
    name: 'integrations_connections',
    fetch: (signal) => fetchConnections(api, signal),
  }),
  refetchInterval: CONNECTIONS_POLL_MS,
  refetchIntervalInBackground: false,
  refetchOnWindowFocus: true,
});
