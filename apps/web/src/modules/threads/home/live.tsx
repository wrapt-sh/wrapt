import { useEffect, useMemo } from 'react';
import type { LiveRow, LiveSourceProps } from '@/shell/sdk';
import { useQuery } from '@tanstack/react-query';
import { countsQuery } from '../api';
import { useThreadProject } from '../hooks/use-thread-project';
import { POOL_POLL_MS } from '../slot-data';
import { useFailedToday } from './queries';

/**
 * Threads' row in Home's "Live now" (SHL-FR-146, plan E10; mockup `lpLive`): "3 agent threads
 * running · 1 failed today", one row while any runs or any of the person's failed today. The count
 * is the server's (`GET /threads/counts`, the same the rail's running dot reads), and it is what the
 * source reports for the Live now word.
 */
export default function ThreadsLive({ report, today, timeZone }: LiveSourceProps) {
  // The query `useThreadCounts` reads (one cache entry, the same 30 s poll), but a failure throws.
  const project = useThreadProject();
  const counts = useQuery({
    ...countsQuery(project),
    refetchInterval: POOL_POLL_MS,
    throwOnError: true,
  }).data;
  const failed = useFailedToday(today, timeZone);
  const rows = useMemo<LiveRow[] | undefined>(() => {
    if (counts === undefined || failed === undefined) return undefined;
    const running = counts.running;
    if (running === 0 && failed.length === 0) return [];
    return [
      {
        id: 'threads',
        module: 'threads',
        href: '/threads',
        // Red while it reports a failure, as its quiet part says (mockup `lpLive`, Focus).
        tone: failed.length > 0 ? 'bad' : 'good',
        text: `${String(running)} agent ${running === 1 ? 'thread' : 'threads'} running`,
        ...(failed.length > 0 ? { detail: `${String(failed.length)} failed today` } : {}),
        rank: 0,
      },
    ];
  }, [counts, failed]);
  // The Live now word counts the threads running, not the row ("0 running · 1 failed today" is 0).
  const running = counts?.running;
  useEffect(() => {
    if (rows !== undefined) report(rows, running);
  }, [rows, running, report]);
  return null;
}
