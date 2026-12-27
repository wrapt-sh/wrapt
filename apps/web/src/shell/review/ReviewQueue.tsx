import { Button } from '@wrapt/ui';
import { useInfiniteQuery } from '@tanstack/react-query';
import { Link, useRouter, useRouterState } from '@tanstack/react-router';
import { lazy, Suspense, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { NewItemsPill } from '@/shell/inbox/NewItemsPill';
import { inboxSearchSchema, type InboxSearch } from '@/shell/routes/search-params';
import { useShellServices } from '@/shell/services';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { proposalListQuery, type ReviewFilters } from './api';
import { groupBySource, queueRows } from './model';
import { ReviewFilterBar } from './ReviewFilterBar';
import { ReviewList } from './ReviewList';
import { useDelayedLoading } from './use-delayed-loading';

const ProposalDetail = lazy(() =>
  import('./ProposalDetail').then((module) => ({ default: module.ProposalDetail })),
);

export function ReviewQueue() {
  const { api } = useShellServices();
  const router = useRouter();
  const rawSearch = useRouterState({ select: (state) => state.location.search });
  const search = inboxSearchSchema.parse(rawSearch);
  const loop = search.loop;
  const filters: ReviewFilters = {
    scope: search.scope ?? 'mine',
    state: search.state ?? 'pending',
    ...(search.kind ? { kind: search.kind } : {}),
    ...(search.target ? { target: search.target } : {}),
    ...(search.source ? { source: search.source } : {}),
    ...(search.loop ? { loop: search.loop } : {}),
  };
  const filterKey = JSON.stringify(filters);
  const query = useInfiniteQuery(proposalListQuery(api, filters));
  const rows = useMemo(
    () => queueRows(query.data?.pages.flatMap((page) => page.items) ?? [], loop),
    [query.data, loop],
  );
  const [requestedPages, setRequestedPages] = useState<{ filter: string; count: number }>();
  const loadingMore =
    requestedPages?.filter === filterKey && (query.data?.pages.length ?? 0) < requestedPages.count;
  useEffect(() => {
    // Keep an accepted append when a live invalidation interrupts its fetch.
    if (loadingMore && !query.isError && query.hasNextPage && !query.isFetching)
      void query.fetchNextPage();
  }, [loadingMore, query]);
  const changeSearch = useCallback(
    (patch: Partial<InboxSearch>) => {
      void router.navigate({
        to: '.',
        search: (previous: Record<string, unknown>) => ({ ...previous, ...patch }),
        resetScroll: false,
      } as never);
    },
    [router],
  );
  const clearFilters = () => {
    changeSearch({
      scope: undefined,
      state: undefined,
      kind: undefined,
      target: undefined,
      source: undefined,
      loop: undefined,
    });
  };
  const scrollRef = useRef<HTMLDivElement>(null);
  const firstVisible = useRef<string | undefined>(undefined);
  const previous = useRef<{ filter: string; keys: string[] }>({ filter: '', keys: [] });
  const [newCount, setNewCount] = useState(0);
  useEffect(() => {
    const keys = groupBySource(rows).flatMap(({ rows }) => rows.map((row) => row.key));
    if (previous.current.filter !== filterKey) {
      setNewCount(0);
      firstVisible.current = undefined;
      if (scrollRef.current) scrollRef.current.scrollTop = 0;
    } else if (
      previous.current.keys.length &&
      firstVisible.current &&
      (scrollRef.current?.scrollTop ?? 0) > 0
    ) {
      const position = keys.indexOf(firstVisible.current);
      const known = new Set(previous.current.keys);
      const added = keys.slice(0, Math.max(0, position)).filter((key) => !known.has(key)).length;
      if (added) setNewCount((count) => count + added);
    }
    previous.current = { filter: filterKey, keys };
  }, [rows, filterKey]);
  const loading = useDelayedLoading(query.isPending);
  const defaultFilters =
    filters.scope === 'mine' &&
    filters.state === 'pending' &&
    !filters.kind &&
    !filters.target &&
    !filters.source &&
    !filters.loop;
  return (
    <div className="@container">
      <h2 className="sr-only">Review proposals</h2>
      <ReviewFilterBar
        filters={filters}
        count={query.isError ? 0 : rows.length}
        onChange={changeSearch}
      />
      <div className="flex min-h-80 @min-[1040px]:grid @min-[1040px]:grid-cols-[420px_minmax(0,1fr)]">
        <section
          aria-label="Review list"
          className={`relative min-w-0 flex-1 @min-[1040px]:border-r @min-[1040px]:border-line ${search.item ? 'hidden @min-[1040px]:block' : ''}`}
        >
          {query.isError ? (
            <div className="p-3">
              <ErrorState
                title="Could not load review proposals"
                onRetry={() => {
                  void query.refetch();
                }}
              />
            </div>
          ) : query.isPending ? (
            loading && (
              <div className="p-3">
                <LoadingState label="Loading review proposals" />
              </div>
            )
          ) : (
            <>
              <NewItemsPill
                count={newCount}
                onClick={() => {
                  scrollRef.current?.scrollTo({ top: 0 });
                  firstVisible.current = undefined;
                  setNewCount(0);
                }}
              />
              {rows.length > 0 && (
                <ReviewList
                  rows={rows}
                  selectedKey={search.item}
                  scrollRef={scrollRef}
                  onFirstVisible={(key) => {
                    firstVisible.current = key;
                    if (!key) setNewCount(0);
                  }}
                />
              )}
              {!rows.length && (
                <div className="p-3">
                  <EmptyState
                    title={
                      defaultFilters
                        ? 'Nothing is waiting for your review'
                        : 'No proposals match these filters'
                    }
                    action={
                      !defaultFilters && (
                        <Button size="sm" variant="ghost" onClick={clearFilters}>
                          Clear filters
                        </Button>
                      )
                    }
                  />
                </div>
              )}
              {query.hasNextPage && (
                <div className="flex justify-end border-t border-line p-3">
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={query.isFetchingNextPage || loadingMore}
                    onClick={() => {
                      setRequestedPages({ filter: filterKey, count: query.data.pages.length + 1 });
                    }}
                  >
                    Load more
                  </Button>
                </div>
              )}
            </>
          )}
        </section>
        <aside className={search.item ? 'min-w-0 flex-1' : 'hidden min-w-0 @min-[1040px]:block'}>
          {search.item ? (
            <>
              <Link
                to="/inbox/$tab"
                params={{ tab: 'review' }}
                search={(previous) => ({ ...previous, item: undefined })}
                resetScroll={false}
                className="m-3 inline-flex rounded-sm px-2 py-1 text-sm text-fg-2 hover:bg-hover @min-[1040px]:hidden"
              >
                Back to review
              </Link>
              <Suspense fallback={<LoadingState label="Loading proposal" />}>
                <ProposalDetail
                  key={search.item}
                  proposalKey={search.item}
                  onClose={() => {
                    changeSearch({ item: undefined });
                  }}
                />
              </Suspense>
            </>
          ) : (
            <div className="flex min-h-60 items-center justify-center p-5 text-md text-fg-2">
              Select a proposal to review
            </div>
          )}
        </aside>
      </div>
    </div>
  );
}

export default ReviewQueue;
