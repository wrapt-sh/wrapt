import { useRouter } from '@tanstack/react-router';
import { useCallback } from 'react';
import type { ProductSearch } from './search-params';

/**
 * Updates the view options in the URL without a history entry (ADR-0026). A field set to
 * `undefined` leaves the URL, so a default never stays in it.
 */
export function useSetSearch(): (patch: Partial<Record<keyof ProductSearch, unknown>>) => void {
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
