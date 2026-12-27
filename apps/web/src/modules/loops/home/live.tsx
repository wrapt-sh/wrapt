import { useQuery } from '@tanstack/react-query';
import { useEffect, useMemo } from 'react';
import { listQueryOptions, moduleRequest, useProjectSlug } from '@/shell/sdk';
import type { LiveRow, LiveSourceProps } from '@/shell/sdk';
import { toPageSnapshot } from '../requests';
import type { LoopPage, PageSnapshot } from '../types';

/** How many loops Live now names; the rest are one "and N more" row. */
const SHOWN = 2;

/**
 * `['loops', 'list', 'loop_runs', {scope: 'running'}]`: the loops with a run queued or running
 * (`q=running:true`, the first two and the total). In collection `loop_runs`, so a run that starts
 * or ends refetches it, as the Loops list does.
 */
const runningLoopsQuery = (project: string | undefined) => {
  const options = listQueryOptions<PageSnapshot<LoopPage>>({
    module: 'loops',
    collection: 'loop_runs',
    params: { scope: 'running', ...(project === undefined ? {} : { project }) },
    fetch: async (signal) => {
      const r = await moduleRequest<LoopPage>('GET', '/api/v1/loops', {
        query: {
          q: 'running:true',
          limit: SHOWN,
          include_total: 'true',
          ...(project === undefined ? {} : { project }),
        },
        signal,
      });
      return { ...r, data: r.data === undefined ? undefined : toPageSnapshot(r.data) };
    },
  });
  return { ...options, select: (s: PageSnapshot<LoopPage>) => s.page };
};

/**
 * Loops' rows in Home's "Live now" (SHL-FR-146, plan E10; mockup `lpLive`): each loop with a run in
 * progress opens that run, then "and N more loops running" past the first two. Green: at work now
 * (Home Focus, plan D7). It reports every running loop for the Live now word.
 */
export default function LoopsLive({ report }: LiveSourceProps) {
  const project = useProjectSlug();
  const page = useQuery({ ...runningLoopsQuery(project), throwOnError: true }).data;
  const rows = useMemo<LiveRow[] | undefined>(() => {
    if (page === undefined) return undefined;
    const out: LiveRow[] = page.items.slice(0, SHOWN).map((loop) => ({
      id: loop.key,
      module: 'loops',
      ref: loop.running_run ?? loop.key,
      label: loop.key,
      text: loop.name,
      detail: 'running',
      tone: 'good',
      rank: 1,
    }));
    const more = (page.total ?? page.items.length) - SHOWN;
    if (more > 0)
      out.push({
        id: 'more',
        module: 'loops',
        href: '/loops',
        text: `and ${String(more)} more ${more === 1 ? 'loop' : 'loops'} running`,
        tone: 'good',
        muted: true,
        rank: 1,
      });
    return out;
  }, [page]);
  // Every loop with a run in progress, also those past the two named: the Live now word counts them.
  const running = page === undefined ? undefined : (page.total ?? page.items.length);
  useEffect(() => {
    if (rows !== undefined) report(rows, running);
  }, [rows, running, report]);
  return null;
}
