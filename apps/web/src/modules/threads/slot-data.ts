import { useQuery } from '@tanstack/react-query';
import { useCurrentUser } from '@/shell/sdk';
import { countsQuery, poolBucketsQuery, poolSummaryQuery } from './api';
import { hasNoWorkingAccount } from './format';
import { useThreadProject } from './hooks/use-thread-project';
import type { PoolSummary, ThreadAgent, ThreadCounts } from './types';

/*
 * The data behind the shell slots of Threads (AG6b D13): the status item, the tab counts and the
 * nav dot. They live in the frame, so they are mounted on every screen and read only two small
 * queries (the counts and the pool).
 */

/** The page the Sessions count and the live dot read; the server's page limit is 200. */
export const OPEN_PAGE_LIMIT = 200;

/** The pool summary has no realtime topic, and the counts back it up: both also refetch on this interval. */
export const POOL_POLL_MS = 30_000;
/**
 * How often an open screen asks for the state of a runner. No event says that a runner starts again
 * or is ready: its state follows from the time of its last poll.
 */
export const RUNNER_POLL_MS = 15_000;

/** The pool summary. Leases move with threads, so it also refetches on the poll interval (D4). */
export function usePoolSummary(): PoolSummary | undefined {
  return useQuery({ ...poolSummaryQuery(), refetchInterval: POOL_POLL_MS }).data;
}

/**
 * The exact open, finished and running totals (`GET /threads/counts`). The shell frames read only
 * this, never the 200-row list (PF-07). It follows `collection:threads` through the realtime
 * bridge, on top of its own interval.
 */
export function useThreadCounts(): ThreadCounts | undefined {
  const project = useThreadProject();
  return useQuery({ ...countsQuery(project), refetchInterval: POOL_POLL_MS }).data;
}

/** Whether any thread has an agent or a machine at work. */
export const anyRunning = (counts: Pick<ThreadCounts, 'running'> | undefined): boolean =>
  (counts?.running ?? 0) > 0;

/**
 * Whether no account of the agent's provider has a working credential. Only an administrator may
 * read the account list, so this is `false` for everyone else (they keep the busy-account text).
 */
export function useNoWorkingAccount(agent: ThreadAgent): boolean {
  const viewer = useCurrentUser();
  const buckets = useQuery({
    ...poolBucketsQuery(),
    enabled: viewer.role === 'admin',
    refetchInterval: POOL_POLL_MS,
  }).data;
  return buckets !== undefined && hasNoWorkingAccount(buckets, agent);
}
