import { useNavigate } from '@tanstack/react-router';
import type { CallFilter, ListFilterSearch } from '../search-params';

/**
 * Sets the Calls list's search text, chip or filters, which live in the URL of the current route
 * (`/meetings` or `/meetings/$key`), keeping the rest of it.
 */
export function useListSearch() {
  const navigate = useNavigate();
  return (
    patch: { q?: string | undefined; filter?: CallFilter | undefined } & ListFilterSearch,
  ): void => {
    void navigate({
      to: '.',
      search: (prev: Record<string, unknown>) => ({ ...prev, ...patch }),
      replace: true,
    } as never);
  };
}
