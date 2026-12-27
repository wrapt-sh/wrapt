import { useRouter } from '@tanstack/react-router';
import { useCallback } from 'react';
import type { CrmSearch } from '../search-params';

/** Changes the URL state of the current CRM route in place (`replace`), dropping what is unset. */
export function useSearchPatch(): (patch: Partial<CrmSearch>) => void {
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
