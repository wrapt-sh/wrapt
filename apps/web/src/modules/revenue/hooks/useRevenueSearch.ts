import { useRouter } from '@tanstack/react-router';
import { useCallback } from 'react';

/** Writes a patch to the current location's search (an undefined value removes the key). */
export function useSearchPatch<S extends object>(): (patch: Partial<S>) => void {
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
