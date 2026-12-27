import { useInfiniteQuery, useQueries } from '@tanstack/react-query';
import { useMemo } from 'react';
import { experimentCountQuery, experimentListQuery } from '../requests';
import type { ExperimentSummary, Tab } from '../types';

export interface ExperimentListState {
  status: 'pending' | 'error' | 'success';
  /** The loaded rows of the tab, in the server's order. */
  rows: ExperimentSummary[];
  /** The number after each tab's label, from the server's totals (not from the loaded rows). */
  counts: Record<'running' | 'drafts' | 'past', string | undefined>;
  hasNextPage: boolean;
  isFetchingNextPage: boolean;
  loadMore: () => void;
  refetch: () => void;
}

/** The server's total, with a plus when it is capped. */
function countText(
  q: { data?: { total?: number; total_capped?: boolean } | undefined } | undefined,
) {
  const total = q?.data?.total;
  return total === undefined ? undefined : `${String(total)}${q?.data?.total_capped ? '+' : ''}`;
}

const COUNTED = ['running', 'drafts', 'past'] as const;

/**
 * The registry list of one tab (`collection:experiments`): the server cuts the tab (`view`) and
 * pages it by cursor, and the tab counts are separate one-row reads that carry the total.
 */
export function useExperimentList(tab: Tab): ExperimentListState {
  const query = useInfiniteQuery(experimentListQuery(tab));
  const totals = useQueries({
    queries: COUNTED.map((view) => experimentCountQuery(view)),
  });
  const rows = useMemo(() => query.data?.pages.flatMap((p) => p.items) ?? [], [query.data]);
  return {
    status: query.status,
    rows,
    counts: {
      running: countText(totals[0]),
      drafts: countText(totals[1]),
      past: countText(totals[2]),
    },
    hasNextPage: query.hasNextPage,
    isFetchingNextPage: query.isFetchingNextPage,
    loadMore: () => {
      void query.fetchNextPage();
    },
    refetch: () => {
      void query.refetch();
    },
  };
}
