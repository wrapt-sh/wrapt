import { defaultRangeExtractor, useVirtualizer } from '@tanstack/react-virtual';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useFillViewport, usePeopleLookup } from '@/shell/sdk';
import { useTaskRows } from '../hooks/use-task-rows';
import { useParentTitles } from '../hooks/use-parent-titles';
import { canReorder } from '../query/rank';
import { useTaskNavigation } from '../hooks/use-task-navigation';
import { useOpenPeekInContext, useOpenTaskInContext } from '../hooks/use-task-context';
import type { Bucket } from '../query/buckets';
import type { TaskSummary } from '../types';
import type { TaskResultsProps } from './TaskBoard';
import { TaskGroupHeader, groupLabel, groupPrefill } from './TaskGroup';
import { TaskListRow } from './TaskListRow';
import { QuickAdd } from './QuickAdd';
import { GroupLoadMore } from './GroupLoadMore';
import { TaskKeyboard } from './TaskKeyboard';
import { groupKeyId } from '../model/groups';

/** The same array while its items are the same, so rows that read it can be memoised. */
function useStableList<T>(list: readonly T[]): readonly T[] {
  const [kept, setKept] = useState(list);
  if (kept === list || (kept.length === list.length && kept.every((item, i) => item === list[i])))
    return kept;
  setKept(list);
  return list;
}

type StreamRow = { bucket: Bucket; index: number; kind: 'task' | 'header' | 'footer'; id: string };
export default function TaskList({
  request,
  page,
  snapshot,
  order,
  singleKeyShortcuts,
  ...appearance
}: TaskResultsProps) {
  const { buckets, paging, observers } = useTaskRows(request, page, snapshot, order, appearance);
  const group = request.group_by?.field ?? 'none';
  const region = useRef<HTMLElement>(null);
  const scroll = useRef<HTMLDivElement>(null);
  const [hasFocus, setHasFocus] = useState(false);
  const [quickAdd, setQuickAdd] = useState<string>();
  useFillViewport(region, '--tasks-h', { min: 0 });
  const stream: StreamRow[] = buckets.flatMap((bucket) => [
    { bucket, index: -1, kind: 'header' as const, id: `header:${groupKeyId(bucket.key)}` },
    ...bucket.items.map((task, index) => ({
      bucket,
      index,
      kind: 'task' as const,
      id: `${groupKeyId(bucket.key)}:${task.key}`,
    })),
    { bucket, index: -1, kind: 'footer' as const, id: `footer:${groupKeyId(bucket.key)}` },
  ]);
  const tasks = stream.filter((r) => r.kind === 'task');
  const virtual = tasks.length > 200;
  const rows = useStableList(buckets.flatMap((b) => b.items));
  const openFullPageNow = useOpenTaskInContext(
    rows.map((row) => row.key),
    'list',
    'List',
  );
  const onOpenNow = useOpenPeekInContext(
    rows.map((row) => row.key),
    'list',
    'List',
    appearance.onOpen,
  );
  const parentTitles = useParentTitles(
    group === 'parent' ? buckets.map((bucket) => bucket.key) : [],
  );
  const { people } = usePeopleLookup(
    group === 'assignee'
      ? buckets.map((bucket) => (bucket.key === null ? null : String(bucket.key)))
      : [],
  );
  const navigation = useTaskNavigation(
    rows,
    'list',
    virtual,
    (key) => {
      if (virtual)
        virtualizer.scrollToIndex(
          stream.findIndex((r) => r.id === key),
          { align: 'auto' },
        );
    },
    singleKeyShortcuts,
    tasks.map((row) => row.id),
  );
  const { activeKey, activeRowId } = navigation;
  // One function for every row (a new one per render would re-render all of them).
  const activateRef = useRef(navigation.activate);
  useLayoutEffect(() => {
    activateRef.current = navigation.activate;
  });
  const activate = useCallback((key: string, rowId: string) => {
    activateRef.current(key, rowId);
  }, []);
  // The open handlers close over the displayed keys; rows get one stable function each so a
  // change elsewhere does not re-render every row.
  const openNow = useRef({ onOpen: onOpenNow, openFullPage: openFullPageNow });
  useLayoutEffect(() => {
    openNow.current = { onOpen: onOpenNow, openFullPage: openFullPageNow };
  });
  const hasOnOpen = onOpenNow !== undefined;
  const onOpen = useMemo(
    () => (hasOnOpen ? (task: TaskSummary) => openNow.current.onOpen?.(task) : undefined),
    [hasOnOpen],
  );
  const openFullPage = useCallback((key: string) => {
    openNow.current.openFullPage(key);
  }, []);
  const active = rows.find((task) => task.key === activeKey);
  const activeIndex = stream.findIndex((r) => r.id === activeRowId);
  // React Compiler cannot memoize TanStack Virtual's mutable instance (D24).
  // eslint-disable-next-line react-hooks/incompatible-library
  const virtualizer = useVirtualizer({
    count: stream.length,
    getScrollElement: () => scroll.current,
    enabled: virtual,
    estimateSize: (index) =>
      stream[index]?.kind === 'footer'
        ? 32
        : stream[index]?.kind === 'header'
          ? stream[index].id === quickAdd
            ? 84
            : 36
          : 40,
    getItemKey: (index) => stream[index]?.id ?? index,
    overscan: 6,
    rangeExtractor: (range) => {
      const header = stream.findLastIndex(
        (row, i) => i <= range.startIndex && row.kind === 'header',
      );
      return [
        ...new Set([
          ...defaultRangeExtractor(range),
          ...(activeIndex < 0 ? [] : [activeIndex]),
          ...(header < 0 ? [] : [header]),
        ]),
      ].sort((a, b) => a - b);
    },
  });
  useEffect(() => {
    if (virtual) virtualizer.measure();
  }, [quickAdd, virtual, virtualizer]);
  function content(row: StreamRow) {
    const { bucket } = row;
    const label = groupLabel(
      bucket.key,
      group,
      appearance.viewer,
      appearance.types,
      parentTitles,
      people,
    );
    if (row.kind === 'header')
      return (
        <>
          <TaskGroupHeader
            bucket={bucket}
            group={group}
            label={label}
            clock={appearance}
            onNewTask={() => {
              setQuickAdd(row.id);
            }}
          />
          {quickAdd === row.id && (
            <QuickAdd
              label={label}
              prefill={groupPrefill(bucket.key, group, appearance)}
              onClose={() => {
                setQuickAdd(undefined);
                document
                  .getElementById(`task-list-${row.id}`)
                  ?.querySelector<HTMLButtonElement>('button')
                  ?.focus();
              }}
            />
          )}
        </>
      );
    return (
      <div className="px-6">
        <GroupLoadMore paging={paging(bucket.key)} />
      </div>
    );
  }
  const render = (row: StreamRow, at: number) => {
    const { bucket, index } = row;
    // Only this row's own flags are passed, so a change of the active row reaches two rows.
    const isActive = row.kind === 'task' && row.id === activeRowId;
    return row.kind === 'task' ? (
      <TaskListRow
        key={row.id}
        {...appearance}
        id={row.id}
        at={at + 1}
        kind="task"
        task={bucket.items[index]}
        before={bucket.items[index - 1]}
        after={bucket.items[index + 1]}
        previous={bucket.items[index - 2]}
        next={bucket.items[index + 2]}
        rows={rows}
        manual={canReorder(group, order)}
        active={isActive}
        focused={hasFocus && isActive}
        tabbable={!virtual && isActive}
        onOpen={onOpen}
        openFullPage={openFullPage}
        onActivate={activate}
      />
    ) : (
      <TaskListRow
        key={row.id}
        {...appearance}
        id={row.id}
        at={at + 1}
        kind={row.kind}
        onActivate={activate}
      >
        {content(row)}
      </TaskListRow>
    );
  };
  return (
    <section
      ref={region}
      aria-label="Task list"
      className="mt-3.5 flex h-(--tasks-h) min-h-0 flex-col"
    >
      {observers}
      {active && (
        <TaskKeyboard
          key={active.key}
          task={active}
          rows={rows}
          navigation={navigation}
          viewer={appearance.viewer}
          manual={canReorder(group, order)}
          onOpen={onOpen}
          openFullPage={openFullPage}
          singleKeyShortcuts={singleKeyShortcuts}
        />
      )}
      <div
        id="task-list"
        ref={scroll}
        role="grid"
        aria-label="Tasks"
        aria-rowcount={stream.length}
        tabIndex={virtual || !activeKey ? 0 : -1}
        aria-activedescendant={virtual && activeKey ? navigation.id(activeKey) : undefined}
        className="min-h-0 flex-1 overflow-auto border-t border-line outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent"
        data-virtualized={virtual}
        onFocusCapture={() => {
          setHasFocus(true);
        }}
        onBlurCapture={(event) => {
          if (!event.currentTarget.contains(event.relatedTarget)) setHasFocus(false);
        }}
      >
        {virtual ? (
          <div style={{ height: virtualizer.getTotalSize(), position: 'relative' }}>
            {virtualizer.getVirtualItems().map((item) => {
              const row = stream[item.index];
              return row ? (
                <div
                  key={item.key}
                  ref={virtualizer.measureElement}
                  data-index={item.index}
                  style={{
                    position: 'absolute',
                    top:
                      row.kind === 'header'
                        ? Math.max(item.start, virtualizer.scrollOffset ?? 0)
                        : item.start,
                    zIndex: row.kind === 'header' ? 1 : undefined,
                    left: 0,
                    width: '100%',
                  }}
                >
                  {render(row, item.index)}
                </div>
              ) : null;
            })}
          </div>
        ) : (
          stream.map(render)
        )}
      </div>
    </section>
  );
}
