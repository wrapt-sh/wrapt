import { toApiError } from '@wrapt/api-client/query';
import { Button } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useEffect, useMemo } from 'react';
import { pipelineQuery, signalsQuery } from '../api';
import type { SignalPage } from '../types';
import { usePagedList } from '../hooks/usePagedList';
import { Page } from './ListParts';
import { SignalRow } from './SignalRow';

/** The cursor that moves from the new signals to the acknowledged ones. */
const REST = 'rest';
const NEW_PREFIX = 'new:';
const ALL_PREFIX = 'all:';

/**
 * One page of the two-phase read: the `new` signals first, then `all` (its acknowledged ones).
 * The API pages by time only, so the phases keep new signals first across pages. The cursor the
 * hook sees names the phase: `new:<c>`, `rest` (start of the second phase) or `all:<c>`.
 */
function phaseQuery(owner: string | undefined, cursor: string | undefined) {
  const phase = cursor?.startsWith(ALL_PREFIX) || cursor === REST ? 'all' : 'new';
  const raw = cursor?.startsWith(NEW_PREFIX)
    ? cursor.slice(NEW_PREFIX.length)
    : cursor?.startsWith(ALL_PREFIX)
      ? cursor.slice(ALL_PREFIX.length)
      : undefined;
  const options = signalsQuery({
    state: phase,
    limit: 50,
    ...(owner === undefined ? {} : { owner }),
    ...(raw === undefined ? {} : { cursor: raw }),
  });
  return {
    ...options,
    select: (page: SignalPage): SignalPage => ({
      ...page,
      next_cursor:
        page.next_cursor != null
          ? `${phase === 'new' ? NEW_PREFIX : ALL_PREFIX}${page.next_cursor}`
          : phase === 'new'
            ? REST
            : null,
    }),
  };
}

/**
 * The Signals tab (P-D1, CRM-FR-30), the mockup's `vCrm` signals panel: new signals first, then
 * the rest, newest first within each (the mockup sorts the same way). The viewer sees only the
 * signals they may read; the server counts the others apart.
 */
export function SignalsList({ owner }: { owner?: string | undefined }) {
  const list = usePagedList((cursor) => phaseQuery(owner, cursor), `all|${owner ?? ''}`);
  // The new signals are exhausted but the first screen is not full (or empty): read on at once.
  const readOn = list.pages[list.pages.length - 1]?.next_cursor === REST;
  useEffect(() => {
    if (readOn && !list.loadingMore && list.pages.length === 1) list.loadMore();
  }, [readOn, list]);
  const pipeline = useQuery(pipelineQuery());
  const stages = useMemo(
    () => new Map((pipeline.data?.stages ?? []).map((s) => [s.key, s.name])),
    [pipeline.data],
  );
  // The new signals come first (their own pages), then the acknowledged ones: the unacknowledged
  // among the `all` pages were already listed. The server's newest-first order holds inside each.
  const firstRest = list.pages.findIndex((page) => page.next_cursor === REST);
  const acknowledged = new Set(
    list.pages.flatMap((page, index) =>
      firstRest !== -1 && index > firstRest
        ? page.items.filter((s) => s.acknowledged_at != null).map((s) => s.id)
        : [],
    ),
  );
  // The two phases refetch apart, so for a moment a row just acknowledged can sit unacknowledged
  // in the stale `new` page and acknowledged in the `all` page: list it once, as acknowledged.
  const rows = list.pages.flatMap((page, index) =>
    firstRest !== -1 && index > firstRest
      ? page.items.filter((s) => s.acknowledged_at != null)
      : page.items.filter((s) => !acknowledged.has(s.id)),
  );
  return (
    <Page>
      <section className="min-w-0 rounded-lg border border-line bg-surface shadow-sm">
        <div className="flex items-center gap-2 px-3.5 pt-3 pb-2.5">
          {/* The mockup's `h3` is an `h2` here: the view bar has the `h1` (axe heading-order). */}
          <h2 className="text-[13px] font-semibold">Signals</h2>
          <span className="flex-1" />
          <span className="text-fg-3">
            From web analytics, product analytics and A/B tests, matched by email domain and network
          </span>
        </div>
        <div className="px-3.5 pb-3.5">
          {list.isPending ? (
            <p role="status" className="py-7 text-center text-fg-3">
              Loading signals…
            </p>
          ) : list.isError ? (
            <div role="alert" className="py-7 text-center text-bad-ink">
              {toApiError(list.error).message || 'Could not load the signals.'}{' '}
              <Button
                size="sm"
                onClick={() => {
                  void list.refetch();
                }}
              >
                Retry
              </Button>
            </div>
          ) : rows.length === 0 ? (
            <div className="px-4 py-7 text-center text-fg-3">No signals yet.</div>
          ) : (
            <ul aria-label="Signals" className="flex flex-col">
              {rows.map((signal) => (
                <SignalRow
                  key={signal.id}
                  signal={signal}
                  stage={
                    signal.company.stage == null
                      ? undefined
                      : (stages.get(signal.company.stage) ?? signal.company.stage)
                  }
                />
              ))}
            </ul>
          )}
          {list.moreFailed ? (
            <div role="alert" className="pt-2 text-bad-ink">
              More could not be loaded.{' '}
              <Button
                size="sm"
                onClick={() => {
                  void list.retryMore();
                }}
              >
                Retry
              </Button>
            </div>
          ) : null}
          {list.hasMore ? (
            <div className="pt-2">
              <Button size="sm" onClick={list.loadMore}>
                Load more
              </Button>
            </div>
          ) : null}
        </div>
      </section>
    </Page>
  );
}
