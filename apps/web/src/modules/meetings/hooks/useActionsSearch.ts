import { useNavigate } from '@tanstack/react-router';
import type { ActionsSearch } from '../search-params';

/** Sets the Action items filters, which live in the URL of `/meetings/actions`. */
export function useActionsSearch() {
  const navigate = useNavigate();
  return (patch: Partial<ActionsSearch>): void => {
    void navigate({
      to: '.',
      search: (prev: Record<string, unknown>) => ({ ...prev, ...patch }),
      replace: true,
    } as never);
  };
}
