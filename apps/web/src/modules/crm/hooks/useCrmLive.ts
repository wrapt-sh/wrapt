import { useQuery } from '@tanstack/react-query';
import { useEffect, useRef } from 'react';
import { listQueryOptions, moduleRequest } from '@/shell/sdk';
import { invalidateCrmLive, projectScope } from '../api';
import type { CompanyPage, DealCard } from '../types';

/*
 * Realtime for the auxiliary reads (CC4b S1). The platform refreshes entities and lists by their
 * topics, but `board`, `timeline` and the like have none. These two "watch" lists sit on
 * `collection:deals` and `collection:companies`, so a `change` frame refetches them; when one is
 * read again (its `dataUpdatedAt` moves) the auxiliary reads and the lists of the other
 * collections are invalidated; the frame itself already refreshed the lists of its own collection
 * (`invalidateCrmLive`). The first load is not a change.
 */

export const dealsWatchQuery = () =>
  listQueryOptions<{ items: DealCard[] }>({
    module: 'crm',
    collection: 'deals',
    params: { watch: true, ...projectScope() },
    fetch: (signal) =>
      moduleRequest<{ items: DealCard[] }>('GET', '/api/v1/deals', {
        query: { limit: 1, ...projectScope() },
        signal,
      }),
  });

export const companiesWatchQuery = () =>
  listQueryOptions<CompanyPage>({
    module: 'crm',
    collection: 'companies',
    params: { watch: true, ...projectScope() },
    fetch: (signal) =>
      moduleRequest<CompanyPage>('GET', '/api/v1/companies', {
        query: { limit: 1, ...projectScope() },
        signal,
      }),
  });

/** Call once per CRM screen (the layout does). */
export function useCrmLive(): void {
  const deals = useQuery(dealsWatchQuery());
  const companies = useQuery(companiesWatchQuery());
  const stamp = `${String(deals.dataUpdatedAt)}:${String(companies.dataUpdatedAt)}`;
  const seen = useRef<{ deals: number; companies: number } | undefined>(undefined);
  useEffect(() => {
    if (deals.dataUpdatedAt === 0 || companies.dataUpdatedAt === 0) return;
    const before = seen.current;
    seen.current = { deals: deals.dataUpdatedAt, companies: companies.dataUpdatedAt };
    if (before === undefined) return;
    if (before.deals === deals.dataUpdatedAt && before.companies === companies.dataUpdatedAt)
      return;
    const changed: string[] = [];
    if (before.deals !== deals.dataUpdatedAt) changed.push('deals');
    if (before.companies !== companies.dataUpdatedAt) changed.push('companies');
    void invalidateCrmLive(changed);
    // eslint-disable-next-line react-hooks/exhaustive-deps -- `stamp` carries both timestamps
  }, [stamp]);
}
