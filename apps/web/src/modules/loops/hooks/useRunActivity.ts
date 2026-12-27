import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useEffect, useRef } from 'react';
import { seedQuery, useCurrentProject } from '@/shell/sdk';
import { invalidateLoopRunLive } from '../invalidation';
import { loopActivityQuery, loopListQuery } from '../requests';
import type { Run } from '../types';

/** What changes when a run appears or moves on: its number and status. */
export const runsSignature = (runs: readonly Pick<Run, 'number' | 'status'>[]): string =>
  runs.map((r) => `${String(r.number)}:${r.status}`).join(',');

/**
 * Follows the run activity of a loop (D4, PRD-05 section 6 "Realtime"). The server sends
 * `collection:loop_runs` for every `loops.run.*` event and nothing on `collection:loops` for
 * runs, so the runs query is what changes first. When a run appears or changes status this
 * invalidates the loop (last-run dot, stats), the list (counts), and the reviews (*Waiting for
 * review*). The first load is not a change.
 */
export function useRunActivity(
  runs: readonly Pick<Run, 'number' | 'status'>[],
  ready: boolean,
): void {
  const seen = useRef<string | undefined>(undefined);
  const signature = runsSignature(runs);
  useEffect(() => {
    if (!ready) return;
    const before = seen.current;
    seen.current = signature;
    if (before === undefined || before === signature) return;
    void refreshAfterRuns();
  }, [ready, signature]);
}

const refreshAfterRuns = (): Promise<void> => invalidateLoopRunLive();

/**
 * Follows the run activity of every loop: the run events say nothing about which
 * loop they belong to, so the list in collection `loop_runs` is read again on each and its last
 * runs compared. A change refreshes the list, the loops read so far and the reviews, whichever loop
 * is open. The first load is not a change.
 */
export function useLoopsActivity(): void {
  const client = useQueryClient();
  // The activity query holds the same page as the list, so it starts from the list's page instead
  // of asking the server for it again (PF-30); a run event still refetches it from the server.
  const project = useCurrentProject()?.slug;
  const list = useQuery(loopListQuery(project));
  const activity = loopActivityQuery(project);
  const listKey = loopListQuery(project).queryKey;
  const seeded = client.getQueryData(activity.queryKey) !== undefined;
  const listReady = list.isSuccess;
  useEffect(() => {
    if (!listReady || seeded) return;
    const from = client.getQueryData(listKey);
    if (from !== undefined) seedQuery(client, activity.queryKey, from);
  }, [client, listReady, seeded, listKey, activity.queryKey]);
  const page = useQuery({ ...activity, enabled: seeded });
  const seen = useRef<string | undefined>(undefined);
  const signature =
    page.data === undefined
      ? undefined
      : page.data.items.map((l) => `${l.key}:${JSON.stringify(l.last_run ?? null)}`).join('|');
  useEffect(() => {
    if (signature === undefined) return;
    const before = seen.current;
    seen.current = signature;
    if (before === undefined || before === signature) return;
    void refreshAfterRuns();
  }, [signature]);
}
