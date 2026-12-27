import { useQueries } from '@tanstack/react-query';
import { useEffect, useMemo } from 'react';
import type { LiveRow, LiveSourceProps } from '@/shell/sdk';
import { resultsQuery } from '../requests';
import { useRunningTestsPage } from './queries';

/** How many running tests Live now names; there is no "and N more" row for tests. */
const SHOWN = 2;

/**
 * A/B Tests' rows in Home's "Live now" (SHL-FR-146, plan E10; mockup `lpLive`): the first two
 * running tests with the share of the planned sample each has reached ("67% of sample"). A test
 * whose results carry no progress, or whose results cannot be read, shows without it: only the
 * list's failure drops the rows. It reports the server's total of running tests, which the Live
 * now word counts (Home Focus, plan D7), also those past the two it names.
 */
export default function AbLive({ report }: LiveSourceProps) {
  const page = useRunningTestsPage(SHOWN);
  const tests = page?.items;
  const total = page?.total;
  const results = useQueries({
    queries: (tests ?? []).map((t) => resultsQuery(t.key, t.version)),
  });
  // A string, so the rows change when a share does and not on every render.
  const shares = JSON.stringify(results.map((r) => r.data?.health?.progress ?? null));
  const ready = tests !== undefined && results.every((r) => r.isSuccess || r.isError);
  const rows = useMemo<LiveRow[] | undefined>(() => {
    if (!ready) return undefined;
    const progress = JSON.parse(shares) as (number | null)[];
    return tests.slice(0, SHOWN).map((t, i) => {
      const share = progress[i];
      return {
        id: t.key,
        module: 'ab',
        ref: t.key,
        label: t.key,
        text: t.title,
        ...(share == null ? {} : { detail: `${String(Math.round(share * 100))}% of sample` }),
        tone: 'quiet' as const,
        rank: 2,
      };
    });
  }, [ready, tests, shares]);
  useEffect(() => {
    if (rows !== undefined) report(rows, total);
  }, [rows, total, report]);
  return null;
}
