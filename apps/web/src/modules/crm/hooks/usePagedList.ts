import { useQueries, type UseQueryOptions } from '@tanstack/react-query';
import { useState } from 'react';

/** A page of a cursor-paged read: the rows and where the next page starts. */
export interface Paged {
  next_cursor?: string | null | undefined;
}

/**
 * "Load more" by cursor for a read that has no infinite-query form here (the platform's bound
 * queries are plain queries). The first page has no cursor; each "more" adds the cursor the last
 * page named, as one more query, so every page stays cached and live on its own and a refetch of
 * the first page does not drop the others. `resetKey` (the filter, the kinds) starts over.
 */
export function usePagedList<T extends Paged>(
  optionsFor: (cursor: string | undefined) => UseQueryOptions<T, Error, T>,
  resetKey: string,
) {
  const [cursors, setCursors] = useState<string[]>([]);
  const [key, setKey] = useState(resetKey);
  if (key !== resetKey) {
    setKey(resetKey);
    setCursors([]);
  }
  const results = useQueries({
    queries: [undefined, ...cursors].map((cursor) => optionsFor(cursor)),
  });
  const pages = results.map((r) => r.data);
  const last = pages[pages.length - 1];
  const lastResult = results[results.length - 1];
  const first = results[0];
  const next = last?.next_cursor ?? undefined;
  return {
    pages: pages.filter((p): p is T => p !== undefined),
    isPending: first?.isPending ?? true,
    isError: first?.isError ?? false,
    error: first?.error ?? null,
    refetch: () => first?.refetch(),
    hasMore: next !== undefined,
    loadingMore: cursors.length > 0 && (lastResult?.isFetching ?? false) && last === undefined,
    moreFailed: cursors.length > 0 && (lastResult?.isError ?? false),
    retryMore: () => lastResult?.refetch(),
    loadMore: () => {
      if (next !== undefined) setCursors((c) => [...c, next]);
    },
  };
}
