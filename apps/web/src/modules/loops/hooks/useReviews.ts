import { useQueries, useQuery } from '@tanstack/react-query';
import { useEffect, useRef } from 'react';
import { invalidateQueries } from '@/shell/sdk';
import { proposalQuery } from '../proposals';
import { loopReviewsQuery } from '../requests';
import type { Shown } from '../review-model';

/** The list of Loops (the pending counts of its rows). */
const listFilter = () => ({
  predicate: (q: { queryKey: readonly unknown[] }): boolean =>
    q.queryKey[0] === 'loops' && q.queryKey[1] === 'list' && q.queryKey[2] === 'loops',
});

/** Loops' own count follows the review module's decisions after a lag (D8). */
export const LIST_RECOUNT_MS = 3000;

/** Reads the list's counts again: Loops counts pending outputs, which feedback updates later. */
export function refreshListCounts(): Promise<void> {
  return invalidateQueries(listFilter());
}

export interface Reviews {
  status: 'pending' | 'error' | 'success';
  /** The proposals still waiting, in the API's order; the proposal's own state is the authority. */
  shown: Shown[];
}

/**
 * The outputs of a loop that wait for review (D8). `GET /loops/{key}/reviews` names them; each
 * `proposal_ref` is read with the shell's review API, and an item whose proposal is no longer
 * `pending` is dropped at once, even while Loops still lists it (its feedback consumer lags).
 * `hidden` holds the proposals decided in this view. When the shown items change, the list's
 * counts are read again.
 */
export function useReviews(key: string, hidden: ReadonlySet<string>): Reviews {
  const reviews = useQuery(loopReviewsQuery(key));
  const items = reviews.data?.items ?? [];
  const proposals = useQueries({ queries: items.map((item) => proposalQuery(item.proposal_ref)) });
  const shown: Shown[] = [];
  items.forEach((item, i) => {
    const proposal = proposals[i]?.data;
    if (proposal?.state === 'pending' && !hidden.has(item.proposal_ref)) {
      shown.push({ item, proposal });
    }
  });

  const signature = shown.map((s) => s.proposal.key).join(',');
  const seen = useRef<string | undefined>(undefined);
  const settled = reviews.status === 'success' && proposals.every((q) => q.status !== 'pending');
  useEffect(() => {
    if (!settled) return;
    const before = seen.current;
    seen.current = signature;
    if (before !== undefined && before !== signature) void refreshListCounts();
  }, [settled, signature]);

  return { status: reviews.status, shown };
}
