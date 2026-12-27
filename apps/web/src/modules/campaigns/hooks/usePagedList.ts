import { useQueries, type UseQueryOptions } from '@tanstack/react-query';
import { useState } from 'react';

/** A page of a cursor-paged read: the rows and where the next page starts. */
export interface Paged {
  next_cursor?: string | null | undefined;
}

/**
 * "Load more" by cursor (plan R4), the CRM `usePagedList` pattern: the first page has no cursor,
 * each "more" adds the cursor the last page named as one more query, so every page stays cached
 * on its own. `resetKey` (the filter, sort and group) starts over from the first page.
 */
export function usePagedList<T extends Paged>(
  optionsFor: (cursor: string | undefined) => UseQueryOptions<T, Error, T>,
  resetKey: string,
  enabled = true,
) {
  const [cursors, setCursors] = useState<string[]>([]);
  const [key, setKey] = useState(resetKey);
  if (key !== resetKey) {
    setKey(resetKey);
    setCursors([]);
  }
  const results = useQueries({
    queries: [undefined, ...cursors].map((cursor) => ({ ...optionsFor(cursor), enabled })),
  });
  const pages = results.map((r) => r.data);
  const last = pages[pages.length - 1];
  const lastResult = results[results.length - 1];
  const first = results[0];
  const next = last?.next_cursor ?? undefined;
  return {
    pages: pages.filter((p): p is T => p !== undefined),
    isPending: enabled && (first?.isPending ?? true),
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
