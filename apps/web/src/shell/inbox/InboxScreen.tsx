import { Button } from '@wrapt/ui';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useInfiniteQuery } from '@tanstack/react-query';
import { useRouter, useRouterState } from '@tanstack/react-router';
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from 'react';
import { getDataLayer } from '@/data/current';
import { notify } from '@/data/notify';
import { getWriteState } from '@/data/write-guard';
import { usePluginEnabled } from '@/shell/plugins/use-plugin-enabled';
import { usePeek } from '@/shell/peek/usePeek';
import { useShellServices } from '@/shell/services';
import { ButtonLink } from '@/shell/frame/ButtonLink';
import { EmptyState, ErrorState, LoadingState } from '@/shell/states/States';
import { INBOX_TABS, inboxSearchSchema, type InboxSearch } from '@/shell/routes/search-params';
import type { SavedView } from '@/shell/views/api';
import { inboxListQuery, type ForwardAction, type InboxTab } from './api';
import {
  applyFilters,
  filtersFromSearch,
  filtersFromQuery,
  filtersToSearch,
  type InboxFilters,
} from './filters';
import { collapses, itemCount, rowsForTab, type InboxRow } from './rows';
import { dropMissing, selectAll, selectRange, toggle } from './selection';
import { createSeenTracker } from './seen';
import { getInboxWrites } from './writes';
import { tabLabels, emptyStates } from './labels';
import { InboxGrid } from './InboxGrid';
import { InboxDetail } from './InboxDetail';
import { BulkBar } from './BulkBar';
import { FilterBar } from './FilterBar';
import { SnoozeMenu } from './SnoozeMenu';
import { NewItemsPill } from './NewItemsPill';
import { useOpenConnection } from './open-connection';
import { CONNECTION_REAUTH, primaryActionTarget } from './primary-action';

const ReviewQueue = lazy(() => import('@/shell/review/ReviewQueue'));

/** The same lazy component serves /inbox and /inbox/$tab. */
export function InboxScreen() {
  const path = useRouterState({ select: (state) => state.location.pathname });
  const tab = INBOX_TABS.find((tab) => path === `/inbox/${tab}`) ?? 'all';
  return tab === 'review' ? (
    <Suspense fallback={<LoadingState label="Loading review queue" />}>
      <ReviewQueue />
    </Suspense>
  ) : (
    <InboxContent key={tab} tab={tab} />
  );
}
function InboxContent({ tab }: { tab: InboxTab }) {
  const { api } = useShellServices();
  const latestRows = useRef<InboxRow[]>([]);
  const [controller, setController] = useState<{
    seen: ReturnType<typeof createSeenTracker>;
    writes: ReturnType<typeof getInboxWrites>;
  }>();
  // The session owns accepted writes; each effect setup owns only its view's dwell tracker.
  useEffect(() => {
    const writes = getInboxWrites(api);
    const seen = createSeenTracker({
      alreadySeen: (id) =>
        latestRows.current.some((row) => row.item.id === id && row.item.seen_at != null),
      send: async (ids) => {
        const rows = rowsForTab(
          latestRows.current.filter((row) => ids.includes(row.item.id)).map((row) => row.item),
          'done',
        );
        if (!(await writes.runWrite({ action: 'seen', rows, idempotencyKey: newIdempotencyKey() })))
          throw new Error('Could not mark read');
      },
    });
    const offSeen = writes.registerSeen(seen);
    setController({ seen, writes });
    return () => {
      offSeen();
      seen.dispose();
    };
  }, [api]);
  return controller ? (
    <InboxList tab={tab} controller={controller} latestRows={latestRows} />
  ) : null;
}
function InboxList({
  tab,
  controller,
  latestRows,
}: {
  tab: InboxTab;
  controller: {
    seen: ReturnType<typeof createSeenTracker>;
    writes: ReturnType<typeof getInboxWrites>;
  };
  latestRows: React.RefObject<InboxRow[]>;
}) {
  const { api, registry, user, features, bootstrap } = useShellServices();
  const tasksEnabled = usePluginEnabled('tasks');
  const router = useRouter(),
    peek = usePeek(),
    openConnection = useOpenConnection();
  const rawSearch = useRouterState({ select: (state) => state.location.search });
  const search = inboxSearchSchema.parse(rawSearch);
  const filters = filtersFromSearch({ ...search, unread: search.unread ? 1 : 0 });
  const query = useInfiniteQuery(inboxListQuery(api, tab, search.item ? 200 : 50));
  const [requestedPages, setRequestedPages] = useState<number>();
  useEffect(() => {
    if (requestedPages === undefined) return;
    if (query.isError || !query.hasNextPage || (query.data?.pages.length ?? 0) >= requestedPages) {
      setRequestedPages(undefined);
    } else if (!query.isFetching) {
      // A seen batch or a live notice can cancel an append to refetch the current pages.
      // Keep the user's request until the additional page has actually arrived.
      void query.fetchNextPage();
    }
  }, [requestedPages, query]);
  const items = useMemo(
    () => [
      ...new Map(
        query.data?.pages.flatMap((page) => page.items).map((item) => [item.id, item]) ?? [],
      ).values(),
    ],
    [query.data],
  );
  const rawRows = useMemo(() => rowsForTab(items, tab), [items, tab]);
  useLayoutEffect(() => {
    latestRows.current = rawRows;
  }, [rawRows, latestRows]);
  const overlays = useSyncExternalStore(
    useCallback((listener) => controller.writes.overlays.subscribe(listener), [controller]),
    useCallback(() => controller.writes.overlays.getSnapshot(), [controller]),
  );
  const displayed = rawRows.flatMap((row) => {
    const overlay = overlays.get(row.key) ?? overlays.get(`i:${row.item.id}`);
    if (overlay?.hidden && (collapses(tab) || (overlay.action === 'done' && tab === 'snoozed')))
      return [];
    return [
      {
        ...row,
        item:
          overlay && 'seen_at' in overlay ? { ...row.item, seen_at: overlay.seen_at } : row.item,
      },
    ];
  });
  const matchingIds = new Set(
    applyFilters(
      displayed.map((row) => row.item),
      filters,
    ).map((item) => item.id),
  );
  const rows = displayed.filter((row) => matchingIds.has(row.item.id));
  const [selection, setSelection] = useState<Set<string>>(new Set());
  const anchor = useRef<string | undefined>(undefined);
  useEffect(() => {
    setSelection((current) => {
      const matching = new Set(
        applyFilters(
          rawRows.map((row) => row.item),
          filters,
        ).map((item) => item.id),
      );
      const next = dropMissing(
        current,
        rawRows.filter((row) => matching.has(row.item.id)),
      );
      return next.size === current.size ? current : next;
    });
  }, [rawRows, filters]);
  const selectedRows = rawRows.filter((row) => selection.has(row.key));
  const [snoozeOpen, setSnoozeOpen] = useState(false);
  const snoozeRow = useRef<InboxRow | undefined>(undefined);
  const snoozeInvoker = useRef<HTMLElement | null>(null);
  const scrollRef = useRef<HTMLDivElement>(null);
  const restoreSnoozeFocus = () =>
    snoozeInvoker.current?.isConnected
      ? snoozeInvoker.current
      : (scrollRef.current?.querySelector<HTMLElement>('[tabindex="0"]') ?? null);
  const firstVisible = useRef<string | undefined>(undefined);
  const previousKeys = useRef<string[]>([]);
  const [newCount, setNewCount] = useState(0);
  useEffect(() => {
    const keys = rows.map((row) => row.key),
      previous = previousKeys.current;
    if (previous.length && firstVisible.current) {
      const position = keys.indexOf(firstVisible.current);
      const added = keys
        .slice(0, Math.max(0, position))
        .filter((key) => !previous.includes(key)).length;
      if (added) setNewCount((count) => count + added);
    }
    previousKeys.current = keys;
  }, [rows]);
  const changeSearch = useCallback(
    (patch: Partial<InboxSearch>, replace = false) => {
      return router.navigate({
        to: '.',
        search: (previous: Record<string, unknown>) => ({ ...previous, ...patch }),
        replace,
        resetScroll: false,
      } as never);
    },
    [router],
  );
  function toggleRow(key: string, range = false) {
    const start = anchor.current;
    setSelection((current) =>
      range ? selectRange(current, start, key, rows) : toggle(current, key),
    );
    if (!range) anchor.current = key;
  }
  async function action(action: ForwardAction, row?: InboxRow, until?: Date) {
    const guard = getWriteState();
    if (guard.disabled) {
      notify({ title: guard.label ?? 'Writes unavailable' });
      return;
    }
    const targets = selectedRows.length ? selectedRows : row ? [row] : [];
    const generation = getDataLayer().generation.current();
    const result = await controller.writes.runWrite({
      action,
      rows: targets,
      idempotencyKey: newIdempotencyKey(),
      timeZone: bootstrap.preferences.time_zone ?? bootstrap.user.timezone,
      ...(until ? { until } : {}),
    });
    if (
      result &&
      targets.length &&
      (action === 'seen' || action === 'unread') &&
      generation === getDataLayer().generation.current()
    )
      notify({
        title: `Marked ${String(itemCount(targets))} ${action === 'seen' ? 'read' : 'unread'}`,
      });
  }
  function openPeek(row: InboxRow) {
    if (row.item.overflow) return;
    controller.seen.opened(row.item.id);
    if (row.item.subject_ref) void peek.open(row.item.subject_ref);
  }
  function open(row: InboxRow) {
    if (row.item.overflow) return;
    controller.seen.opened(row.item.id);
    if (
      !window.matchMedia('(min-width: 1040px)').matches &&
      row.item.subject_ref &&
      row.item.type_id !== CONNECTION_REAUTH
    ) {
      openPeek(row);
      return;
    }
    void changeSearch({
      item: row.item.id,
      group: row.key.startsWith('g:') ? (row.item.group_key ?? undefined) : undefined,
    });
  }
  function primary(row: InboxRow) {
    const item = row.item;
    if (item.overflow) return;
    controller.seen.opened(item.id);
    const target = primaryActionTarget(
      item,
      registry
        .visibleModules({ role: user.role, features })
        .some((module) => module.inbox?.[item.type_id]),
      tasksEnabled,
    );
    if (target.kind === 'custom') {
      void changeSearch({ item: item.id, group: item.group_key ?? undefined });
      return;
    }
    if (target.kind === 'connection') void openConnection(target.id);
    else if (target.kind === 'navigate') void router.navigate({ href: target.href } as never);
    else if (target.kind === 'peek') openPeek(row);
  }
  const selected = search.item
    ? (rawRows.find((row) => row.item.id === search.item) ??
      (search.group && collapses(tab)
        ? rawRows.find((row) => row.item.group_key === search.group)
        : undefined) ??
      rawRows.find((row) => row.item.subject_ref === search.item))
    : undefined;
  const currentDetail = selected ? displayed.find((row) => row.key === selected.key) : undefined;
  const lookupTarget = `${search.item ?? ''}:${search.group ?? ''}`;
  const [lookup, setLookup] = useState({ target: lookupTarget, pages: 5 });
  const budget = lookup.target === lookupTarget ? lookup.pages : 5;
  const looking =
    !!search.item &&
    !selected &&
    !query.isError &&
    (query.isPending ||
      query.isFetchingNextPage ||
      (query.hasNextPage && query.data.pages.length < budget));
  useEffect(() => {
    if (
      search.item &&
      !selected &&
      !query.isError &&
      !query.isFetching &&
      query.hasNextPage &&
      (query.data?.pages.length ?? 0) < budget
    )
      void query.fetchNextPage();
  }, [search.item, selected, query, budget]);
  const selectedId = selected?.item.id;
  useEffect(() => {
    if (!query.isError && selectedId) {
      controller.seen.opened(selectedId);
      if (search.item !== selectedId && search.group) void changeSearch({ item: selectedId }, true);
    }
  }, [selectedId, search.item, search.group, query.isError, controller.seen, changeSearch]);
  const [showLoading, setShowLoading] = useState(false);
  useEffect(() => {
    if (!query.isPending) {
      setShowLoading(false);
      return;
    }
    const timer = setTimeout(() => {
      setShowLoading(true);
    }, 300);
    return () => {
      clearTimeout(timer);
    };
  }, [query.isPending]);
  function changeFilters(next: InboxFilters) {
    const params = filtersToSearch(next);
    void changeSearch({
      unread: next.unread || undefined,
      class: params.class,
      severity: params.severity,
      module: params.module,
      view: undefined,
    });
  }
  function applyView(view: SavedView) {
    const parsed = filtersFromQuery(view.query),
      params = filtersToSearch(parsed.model);
    if (parsed.unknown) notify({ title: 'Some conditions of this view are not used here' });
    const target = INBOX_TABS.find((tab) => tab === view.layout.tab) ?? tab;
    void router.navigate({
      to: '/inbox/$tab',
      params: { tab: target },
      search: {
        unread: parsed.model.unread || undefined,
        class: params.class,
        severity: params.severity,
        module: params.module,
        view: view.id,
      },
    } as never);
  }
  return (
    <div className="@container">
      <FilterBar
        filters={filters}
        tab={tab}
        onChange={changeFilters}
        onApply={applyView}
        count={query.isError ? 0 : rows.length}
      />
      <div className="flex min-h-80 @min-[1040px]:grid @min-[1040px]:grid-cols-[420px_minmax(0,1fr)]">
        <section
          aria-label="Inbox list"
          className={`relative min-w-0 flex-1 @min-[1040px]:border-r @min-[1040px]:border-line ${search.item && !selected?.item.subject_ref ? 'max-[1039px]:hidden' : ''}`}
        >
          {!query.isError && !query.isPending && (
            <BulkBar
              rows={rows}
              selection={selection}
              onSelectAll={() => {
                setSelection(
                  rows.length && rows.every((row) => selection.has(row.key))
                    ? new Set()
                    : selectAll(rows),
                );
              }}
              onClear={() => {
                setSelection(new Set());
              }}
              onAction={(action) => {
                void actionHandler(action);
              }}
              snoozeOpen={snoozeOpen && selectedRows.length > 0}
              onSnoozeOpen={setSnoozeOpen}
              snoozeFinalFocus={restoreSnoozeFocus}
              onSnooze={(until) => {
                setSnoozeOpen(false);
                void action('snooze', snoozeRow.current, until);
              }}
            />
          )}
          {query.isError ? (
            <div className="p-3">
              <ErrorState
                title="Could not load Inbox"
                onRetry={() => {
                  void query.refetch();
                }}
              />
            </div>
          ) : query.isPending ? (
            showLoading ? (
              <div className="p-3">
                <LoadingState label="Loading Inbox" />
                <div aria-hidden="true" className="flex flex-col gap-2">
                  {Array.from({ length: 5 }, (_, index) => (
                    <div
                      key={index}
                      className="h-10 animate-pulse rounded-sm bg-hover motion-reduce:animate-none"
                    />
                  ))}
                </div>
              </div>
            ) : null
          ) : (
            <>
              <NewItemsPill
                count={newCount}
                onClick={() => {
                  scrollRef.current?.scrollTo({ top: 0 });
                  firstVisible.current = rows[0]?.key;
                  setNewCount(0);
                }}
              />
              <InboxGrid
                rows={rows}
                detailKey={currentDetail?.key}
                selection={selection}
                seen={controller.seen}
                onToggle={toggleRow}
                onClear={() => {
                  setSelection(new Set());
                }}
                onAction={(next, row, until) => {
                  void action(next, row, until);
                }}
                onOpen={open}
                onPeek={openPeek}
                onPrimary={primary}
                onSnooze={(row) => {
                  snoozeRow.current = row;
                  snoozeInvoker.current =
                    document.activeElement instanceof HTMLElement ? document.activeElement : null;
                  setSnoozeOpen(true);
                }}
                onFirstVisible={(key) => {
                  firstVisible.current = key;
                }}
                scrollRef={scrollRef}
              />
              {rows.length === 0 && (
                <div className="p-3">
                  <EmptyState
                    title={items.length ? 'No items match these filters' : emptyStates[tab]}
                  />
                </div>
              )}
              <div className="flex items-center justify-between gap-2 border-t border-line p-3 text-sm text-fg-2">
                {query.hasNextPage && (
                  <span>Matches among the first {items.length.toLocaleString('en')} items</span>
                )}
                {query.hasNextPage && (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={query.isFetchingNextPage || requestedPages !== undefined}
                    onClick={() => {
                      setRequestedPages(query.data.pages.length + 1);
                    }}
                  >
                    Load more
                  </Button>
                )}
              </div>
            </>
          )}
          {selectedRows.length === 0 && (
            <SnoozeMenu
              hidden
              finalFocus={restoreSnoozeFocus}
              open={snoozeOpen}
              onOpenChange={setSnoozeOpen}
              onSnooze={(until) => {
                setSnoozeOpen(false);
                void action('snooze', snoozeRow.current, until);
              }}
            />
          )}
        </section>
        {!query.isError && (
          <aside className={search.item ? 'min-w-0 flex-1' : 'hidden min-w-0 @min-[1040px]:block'}>
            {currentDetail ? (
              <InboxDetail
                item={currentDetail.item}
                onAction={(next, until) => {
                  void action(next, currentDetail, until);
                }}
                onPeek={() => {
                  openPeek(currentDetail);
                }}
                onPrimary={() => {
                  primary(currentDetail);
                }}
                onSelect={() => {
                  toggleRow(currentDetail.key);
                }}
                onClose={() => {
                  void changeSearch({ item: undefined, group: undefined });
                }}
              />
            ) : search.item ? (
              <div className="p-5">
                {looking ? (
                  <LoadingState label="Looking for the item" />
                ) : query.hasNextPage ? (
                  <EmptyState
                    title={`Not found in the first ${items.length.toLocaleString('en')} items of ${tabLabels[tab]}`}
                    action={
                      <Button
                        size="sm"
                        onClick={() => {
                          setLookup({
                            target: lookupTarget,
                            pages: (query.data?.pages.length ?? 0) + 5,
                          });
                        }}
                      >
                        Keep looking
                      </Button>
                    }
                  />
                ) : (
                  <EmptyState
                    title={`This item is no longer in ${tabLabels[tab]}`}
                    action={
                      <div className="flex gap-2">
                        <ButtonLink
                          to="/inbox/$tab"
                          params={{ tab: 'all' }}
                          search={{ item: search.item } as never}
                        >
                          Look in All
                        </ButtonLink>
                        <ButtonLink
                          to="/inbox/$tab"
                          params={{ tab: 'done' }}
                          search={{ item: search.item } as never}
                        >
                          Look in Done
                        </ButtonLink>
                      </div>
                    }
                  />
                )}
              </div>
            ) : (
              <div className="flex min-h-60 items-center justify-center p-5 text-md text-fg-2">
                Select an item to see its details
              </div>
            )}
          </aside>
        )}
      </div>
    </div>
  );
  function actionHandler(next: ForwardAction) {
    return action(next);
  }
}
