import { useRouter } from '@tanstack/react-router';
import { useCallback } from 'react';
import type { CampaignsSearch } from '../search-params';

/**
 * Changes the URL state of a campaigns route in place (`replace`), dropping what is unset. The
 * list route's search is the default; the page passes `CampaignSearch`.
 */
export function useSearchPatch<S extends object = CampaignsSearch>(): (patch: Partial<S>) => void {
  const router = useRouter();
  return useCallback(
    (patch) => {
      void router.navigate({
        to: '.',
        search: (previous: Record<string, unknown>) => {
          const next: Record<string, unknown> = { ...previous, ...patch };
          for (const [k, v] of Object.entries(next))
            if (v === undefined) Reflect.deleteProperty(next, k);
          return next;
        },
        replace: true,
      } as never);
    },
    [router],
  );
}
