import type { QueryClient, QueryKey } from '@tanstack/react-query';

/**
 * Starts a query from data another query already read (PF-30), without losing an invalidation
 * that arrived while that read was in flight: `setQueryData` clears the flag, so it is set again
 * and the query refetches once it is enabled.
 */
export function seedQuery(client: QueryClient, queryKey: QueryKey, data: unknown): void {
  const wasInvalidated = client.getQueryState(queryKey)?.isInvalidated === true;
  client.setQueryData(queryKey, data);
  if (wasInvalidated) void client.invalidateQueries({ queryKey, exact: true, refetchType: 'none' });
}
