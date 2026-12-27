import { useQueries } from '@tanstack/react-query';
import { useState } from 'react';
import { loopRunsQuery } from '../requests';
import type { Run } from '../types';

export interface RunsState {
  status: 'pending' | 'error' | 'success';
  runs: Run[];
  /** The first page only: the newest runs, which is what run activity watches. */
  latest: Run[];
  /** The first page has loaded. */
  ready: boolean;
  /** The cursor "Show more" asks for next, when there is a further page. */
  more: boolean;
  showMore: () => void;
  loadingMore: boolean;
  /** A run of the loop is queued or running (first page only: the newest runs). */
  active: boolean;
}

/**
 * The run history of a loop: the first page (`collection:loop_runs`, so run change frames refetch
 * it) and the pages "Show more" added (D4).
 */
export function useRuns(key: string): RunsState {
  const [cursors, setCursors] = useState<string[]>([]);
  const results = useQueries({
    queries: [undefined, ...cursors].map((cursor) => loopRunsQuery(key, cursor)),
  });
  const first = results[0];
  const last = results[results.length - 1];
  const runs = results.flatMap((r) => r.data?.items ?? []);
  const next = last?.data?.next_cursor ?? undefined;
  return {
    status: first?.status ?? 'pending',
    runs,
    latest: first?.data?.items ?? [],
    ready: first?.status === 'success',
    more: next !== undefined,
    showMore: () => {
      if (next) setCursors((c) => [...c, next]);
    },
    loadingMore: last?.isFetching === true && cursors.length > 0 && last.data === undefined,
    active: (first?.data?.items ?? []).some((r) => r.status === 'queued' || r.status === 'running'),
  };
}
