import { useSearch } from '@tanstack/react-router';
import { threadSearchSchema, type ThreadSearch } from '../search-params';

/** The thread URL params (`new`, `task`, `title`, `from`, `mode`) from whichever route is open. */
export function useThreadSearch(): ThreadSearch {
  const search: unknown = useSearch({ strict: false });
  return threadSearchSchema.parse(search ?? {});
}
