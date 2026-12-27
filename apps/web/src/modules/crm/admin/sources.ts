import type { Paths } from '@wrapt/api-client/client';
import type { FetchResultLike } from '@wrapt/api-client/query';
import { auxQueryOptions, moduleRequest } from '@/shell/sdk';

type SourceList =
  Paths['/api/v1/revenue/sources']['get']['responses'][200]['content']['application/json'];
export type RevenueSource = SourceList['items'][number];

/**
 * The Stripe sources connected in Revenue (admin read), for the "Stripe account" row: the label, the
 * state and when the last pull ran. The screen reads it for display only; Revenue owns the source.
 */
export const revenueSourcesQuery = () => ({
  ...auxQueryOptions<RevenueSource[]>({
    module: 'crm',
    name: 'revenue-sources',
    fetch: async (signal): Promise<FetchResultLike<RevenueSource[]>> => {
      const result = await moduleRequest<SourceList>('GET', '/api/v1/revenue/sources', { signal });
      return result.error !== undefined || !result.response.ok || !result.data
        ? { error: result.error, response: result.response }
        : { data: result.data.items, response: result.response };
    },
  }),
  staleTime: 60_000,
});

/** `13:30` in the viewer's time zone, or null when the source never synced. */
export function syncedAt(source: RevenueSource | undefined): string | null {
  const iso = source?.last_pull_at ?? source?.last_event_at ?? null;
  if (iso === null || Number.isNaN(Date.parse(iso))) return null;
  return new Date(iso).toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
}
