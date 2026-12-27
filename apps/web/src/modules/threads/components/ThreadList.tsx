import { Button, Icon, useVirtualRows } from '@wrapt/ui';
import { useQueries, useQuery, useQueryClient } from '@tanstack/react-query';
import { useParams, useSearch } from '@tanstack/react-router';
import { ChevronDown, CirclePlus } from 'lucide-react';
import { useRef, useState } from 'react';
import { usePhoneLayout, useWriteState } from '@/shell/sdk';
import { countsQuery, optionsQuery, threadListQuery, type ThreadFilterParams } from '../api';
import { filterLabel } from '../format';
import { inFixedOrder } from '../model-controls';
import { useThreadFilter } from '../hooks/use-thread-filter';
import { useNewThread } from '../hooks/use-new-thread';
import { inProject, useThreadProject } from '../hooks/use-thread-project';
import type { ThreadPage, ThreadSummary } from '../types';
import { ThreadFilter } from './ThreadFilter';
import { ThreadRow } from './ThreadRow';

/** The Open group shows up to one server page of 200; beyond it the count reads "200+". */
const OPEN_LIMIT = 200;
const FINISHED_PAGE = 20;

export const openListParams = { group: 'open', limit: OPEN_LIMIT } as const;
/** The list filter's part of the list params (`owner` as an id, `agent` as the include-list). */
const filterOf = (filter: ThreadFilterParams) => ({
  ...(filter.owner === undefined ? {} : { owner: filter.owner }),
  ...(filter.agent && filter.agent.length > 0 ? { agent: [...filter.agent] } : {}),
});
const finishedParams = (project: string | undefined, filter: ThreadFilterParams, cursor?: string) =>
  ({
    group: 'finished',
    limit: FINISHED_PAGE,
    ...(cursor ? { cursor } : {}),
    ...inProject(project),
    ...filterOf(filter),
  }) as const;

/** Whether the Done group is open: kept for the session, since opening a thread remounts the list. */
const DONE_OPEN_KEY = 'threads.done-open';
const readDoneOpen = (): boolean => {
  try {
    return sessionStorage.getItem(DONE_OPEN_KEY) === '1';
  } catch {
    return false;
  }
};
const writeDoneOpen = (open: boolean): void => {
  try {
    sessionStorage.setItem(DONE_OPEN_KEY, open ? '1' : '0');
  } catch {
    // Private mode: the group closes on the next mount.
  }
};

/**
 * The cursors of the Finished pages already in the cache, so the list keeps its pages when the
 * screen remounts (opening another thread mounts the frame again).
 */
function cachedCursors(read: (cursor: string | undefined) => ThreadPage | undefined): string[] {
  const cursors: string[] = [];
  let page = read(undefined);
  while (page?.next_cursor) {
    const next = read(page.next_cursor);
    if (!next) break;
    cursors.push(page.next_cursor);
    page = next;
  }
  return cursors;
}

/** The group label (mockup `.th-grp`): "Threads", then the filter text while a filter is on. */
function GroupName({ name, filter }: { name: string; filter?: string }) {
  return (
    <div className="flex items-center gap-1.5 px-2 pt-3.5 pb-1.25 text-[12px] font-medium text-fg-3">
      {name}
      {filter ? (
        <span title={filter} className="min-w-0 truncate font-normal text-fg-3">
          {'· '}
          {filter}
        </span>
      ) : null}
    </div>
  );
}

const NOTE = 'px-2 py-1.5 text-[12.5px] text-fg-3';

/** The Done group's button (mockup `.th-grp-btn`): the count and a chevron that turns when open. */
function DoneButton({
  count,
  open,
  onToggle,
}: {
  count: number | undefined;
  open: boolean;
  onToggle: () => void;
}) {
  return (
    <button
      type="button"
      aria-expanded={open}
      onClick={onToggle}
      className="flex w-full cursor-pointer items-center gap-1.5 rounded-md px-2 pt-3.5 pb-1.25 text-left text-[12px] font-medium text-fg-3 outline-offset-[-2px] hover:text-fg focus-visible:outline-2 focus-visible:outline-accent"
    >
      Done
      {count === undefined ? null : (
        <span className="text-[11px] font-normal tabular-nums">{count}</span>
      )}
      <Icon
        icon={ChevronDown}
        size={12}
        className={`transition-transform duration-(--dur-fast) ${open ? '' : '-rotate-90'}`}
      />
    </button>
  );
}

/** One line of the windowed list: a group name, a thread, the Done button or its tail. */
type Entry =
  | { id: string; kind: 'name'; name: string }
  | { id: string; kind: 'done' }
  | { id: string; kind: 'thread'; thread: ThreadSummary }
  | { id: string; kind: 'error' }
  | { id: string; kind: 'more' };

/** Above this many threads the list mounts a window of rows (`useVirtualRows`' threshold). */
const WINDOW_ABOVE = 200;

/**
 * The list pane (mockup `thSide`): the `.th-top` row (New thread, the filter), the Threads group
 * and the collapsed Done group with its count. Done and failed threads are in Done (`group=finished`).
 */
export function ThreadList() {
  const params = useParams({ strict: false });
  const current = typeof params.key === 'string' ? params.key.toUpperCase() : undefined;
  // The open subagent (TC7) is marked under its thread instead of the thread's row.
  const search: { subagent?: unknown } = useSearch({ strict: false });
  const subagent = typeof search.subagent === 'string' ? search.subagent : undefined;
  const rowProps = (thread: ThreadSummary) => ({
    thread,
    selected: thread.key === current,
    activeSubagent: thread.key === current ? subagent : undefined,
  });
  const phone = usePhoneLayout();
  const queryClient = useQueryClient();
  const newThread = useNewThread();
  const write = useWriteState();
  const filter = useThreadFilter();
  const filterParams = filter.params;
  const project = useThreadProject();
  const options = inFixedOrder(useQuery(optionsQuery()).data?.agents ?? []);
  const label = filterLabel(filter.mine, filter.agents, options);
  const counts = useQuery(countsQuery(project, filterParams)).data;

  const [doneOpen, setDoneOpen] = useState(readDoneOpen);
  const open = useQuery(
    threadListQuery({ ...openListParams, ...inProject(project), ...filterOf(filterParams) }),
  );
  // The Done pages shown, for the filter they were read under: another filter starts again.
  const filterKey = JSON.stringify(filterParams);
  const [paged, setPaged] = useState<{ key: string; cursors: string[] }>(() => ({
    key: filterKey,
    cursors: cachedCursors((cursor) =>
      queryClient.getQueryData<ThreadPage>(
        threadListQuery(finishedParams(project, filterParams, cursor)).queryKey,
      ),
    ),
  }));
  const cursors = paged.key === filterKey ? paged.cursors : [];
  const pages = useQueries({
    queries: [undefined, ...cursors].map((cursor) => ({
      ...threadListQuery(finishedParams(project, filterParams, cursor)),
      enabled: doneOpen,
    })),
  });
  const last = pages.at(-1)?.data;
  const finished = doneOpen ? pages.flatMap((page) => page.data?.items ?? []) : [];
  const scroll = useRef<HTMLElement>(null);
  const openThreads = open.data?.items ?? [];
  const windowed = openThreads.length + finished.length > WINDOW_ABOVE;
  const failed = doneOpen && pages.some((page) => page.isError);
  const next = doneOpen ? last?.next_cursor : undefined;
  // The group shows while the server counts finished threads, or some are already loaded.
  const showDone = (counts?.finished ?? 0) > 0 || finished.length > 0;
  const toggleDone = (): void => {
    setDoneOpen((previous) => {
      writeDoneOpen(!previous);
      return !previous;
    });
  };
  const entries: Entry[] = windowed
    ? [
        { id: 'name:open', kind: 'name', name: 'Threads' },
        ...openThreads.map((thread) => ({ id: thread.key, kind: 'thread' as const, thread })),
        ...(showDone ? [{ id: 'done', kind: 'done' as const }] : []),
        ...finished.map((thread) => ({ id: thread.key, kind: 'thread' as const, thread })),
        ...(failed ? [{ id: 'error', kind: 'error' as const }] : []),
        ...(next ? [{ id: 'more', kind: 'more' as const }] : []),
      ]
    : [];
  const showMore = next ? (
    <Button
      size="sm"
      variant="ghost"
      onClick={() => {
        setPaged((previous) => ({
          key: filterKey,
          cursors: [...(previous.key === filterKey ? previous.cursors : []), next],
        }));
      }}
    >
      Show more
    </Button>
  ) : null;
  const rows = useVirtualRows({
    count: entries.length,
    getScrollElement: () => scroll.current,
    // One line per thread (mockup `.th-main`: 30 px); the group lines are a little taller.
    estimateSize: (index) => (entries[index]?.kind === 'thread' ? 31 : 36),
    activeIndex: entries.findIndex(
      (entry) => entry.kind === 'thread' && entry.thread.key === current,
    ),
    measure: true,
  });
  const doneButton = <DoneButton count={counts?.finished} open={doneOpen} onToggle={toggleDone} />;

  return (
    <nav
      ref={scroll}
      aria-label="Threads"
      className={
        phone
          ? 'flex h-full min-h-0 flex-col gap-px overflow-y-auto px-2 pt-2 pb-5'
          : 'flex min-h-0 flex-col gap-px overflow-y-auto border-b border-line px-2 pt-2 pb-5 max-[860px]:max-h-60 min-[861px]:border-r min-[861px]:border-b-0'
      }
    >
      <div className="flex items-center gap-0.5">
        <button
          type="button"
          disabled={write.disabled}
          aria-current={current === undefined ? 'page' : undefined}
          onClick={newThread}
          className="flex h-8 min-w-0 flex-1 cursor-pointer items-center gap-2.25 rounded-md px-2 text-left font-medium text-fg outline-offset-[-2px] hover:bg-hover focus-visible:outline-2 focus-visible:outline-accent disabled:cursor-default disabled:opacity-50 aria-[current=page]:bg-selected"
        >
          <Icon icon={CirclePlus} size={16} className="text-fg-2" />
          <span>New thread</span>
        </button>
        <ThreadFilter />
      </div>
      {windowed ? (
        <div style={{ height: rows.totalSize, position: 'relative' }}>
          {rows.items.map((item) => {
            const entry = entries[item.index];
            return entry ? (
              <div
                key={item.key}
                ref={rows.measureElement}
                data-index={item.index}
                style={{ position: 'absolute', top: item.start, left: 0, width: '100%' }}
              >
                {entry.kind === 'name' ? (
                  <GroupName name={entry.name} {...(label ? { filter: label } : {})} />
                ) : entry.kind === 'done' ? (
                  doneButton
                ) : entry.kind === 'thread' ? (
                  <ThreadRow {...rowProps(entry.thread)} />
                ) : entry.kind === 'error' ? (
                  <p className={NOTE}>Could not load the done threads.</p>
                ) : (
                  <div className="px-2 py-1.5">{showMore}</div>
                )}
              </div>
            ) : null;
          })}
        </div>
      ) : (
        <>
          <div role="group" aria-label="Threads" className="flex flex-col gap-px">
            <GroupName name="Threads" {...(label ? { filter: label } : {})} />
            {open.isError ? (
              <p className={NOTE}>Could not load the threads.</p>
            ) : open.isPending ? (
              <p className={NOTE}>Loading threads…</p>
            ) : open.data.items.length === 0 ? (
              filter.filtered ? (
                <div className="flex flex-wrap items-baseline gap-1.5 px-2 py-1.5 text-[12.5px] text-fg-3">
                  No open threads match.
                  <button
                    type="button"
                    className="cursor-pointer text-accent-ink hover:underline"
                    onClick={filter.reset}
                  >
                    Show all
                  </button>
                </div>
              ) : (
                <p className={NOTE}>No open threads.</p>
              )
            ) : (
              open.data.items.map((thread) => <ThreadRow key={thread.key} {...rowProps(thread)} />)
            )}
          </div>
          {showDone ? (
            <div role="group" aria-label="Done" className="flex flex-col gap-px">
              {doneButton}
              {finished.map((thread) => (
                <ThreadRow key={thread.key} {...rowProps(thread)} />
              ))}
              {failed ? <p className={NOTE}>Could not load the done threads.</p> : null}
              {next ? <div className="px-2 py-1.5">{showMore}</div> : null}
            </div>
          ) : null}
        </>
      )}
    </nav>
  );
}
