import { Button, Icon, Input } from '@wrapt/ui';
import { useInfiniteQuery, useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { ViewBarSlot, useCurrentProject } from '@/shell/sdk';
import { useBoardActions } from '../../actions';
import {
  boardsSubtitle,
  FILTERS,
  folderChips,
  folderParam,
  listedTemplates,
  previewFor,
  SORTS,
  type FolderChoice,
} from '../../list-model';
import { boardsQuery, foldersQuery, templatesQuery } from '../../requests';
import type { BoardFilter, BoardSort } from '../../types';
import { BoardCard } from './BoardCard';
import { FolderBar } from './FolderBar';
import { TemplateCard } from './TemplateCard';
import { TemplatePicker } from './TemplatePicker';

/** A value that follows `value` after it has stood still for `ms` (the search request waits). */
function useDebounced<T>(value: T, ms: number): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => {
      setSettled(value);
    }, ms);
    return () => {
      clearTimeout(timer);
    };
  }, [value, ms]);
  return settled;
}

const SEARCH_DELAY_MS = 200;

/**
 * The Boards list (mockup `vBoardList`): a filter (All, Mine, Starred, Templates), a search, a sort
 * and "New board" in one row, then the card grid. The Templates tab lists the templates of the
 * picker; a card there makes a board from it. `pickerOpen` is the route's `?new=1`.
 */
export function BoardsList({
  pickerOpen,
  onPickerChange,
}: {
  pickerOpen: boolean;
  onPickerChange: (open: boolean) => void;
}) {
  const [filter, setFilter] = useState<BoardFilter>('all');
  const [sort, setSort] = useState<BoardSort>('opened');
  const [search, setSearch] = useState('');
  const [folder, setFolder] = useState<FolderChoice>('all');
  const q = useDebounced(search, SEARCH_DELAY_MS);
  const actions = useBoardActions();
  const project = useCurrentProject()?.slug;
  const templatesView = filter === 'templates';

  const boards = useInfiniteQuery({
    ...boardsQuery({ filter, sort, q, folder: folderParam(folder) }, project),
    enabled: !templatesView,
    // Opening a board changes the "Last opened" order: every visit to the list reads it again,
    // whether or not the open's invalidation reached the list before it mounted.
    refetchOnMount: 'always',
  });
  // The folders carry their own counts; they are read again with every visit and whenever the
  // list is read again (a move by another client reaches the list as a change of collection
  // `boards`, and the counts follow it).
  const folders = useQuery({ ...foldersQuery(project), refetchOnMount: 'always' });
  const folderList = useMemo(() => folders.data?.items ?? [], [folders.data]);
  const listRead = boards.dataUpdatedAt;
  const refetchFolders = folders.refetch;
  const lastRead = useRef(listRead);
  useEffect(() => {
    if (listRead === lastRead.current) return;
    // A list not read yet (a new filter) is no change; the first read comes with the folders'.
    const first = lastRead.current === 0;
    lastRead.current = listRead;
    if (listRead !== 0 && !first) void refetchFolders();
  }, [listRead, refetchFolders]);
  // A folder deleted elsewhere takes its choice with it. Only a folder the list has shown goes
  // back to All boards: one just created is not in the list until it is read again.
  const seenFolders = useRef(new Set<string>());
  useEffect(() => {
    if (!folders.isSuccess) return;
    const gone = folder !== 'all' && folder !== 'none' && seenFolders.current.has(folder);
    for (const f of folderList) seenFolders.current.add(f.id);
    if (gone && !folderList.some((f) => f.id === folder)) setFolder('all');
  }, [folders.isSuccess, folderList, folder]);
  // The picker's templates also draw the thumbnails of boards made from them.
  const templates = useQuery(templatesQuery());
  const allTemplates = useMemo(() => templates.data?.items ?? [], [templates.data]);

  const items = useMemo(() => {
    const rows = boards.data?.pages.flatMap((page) => page.items) ?? [];
    // A board unstarred on this tab leaves it at once, before the list is read again.
    return filter === 'starred' ? rows.filter((b) => b.starred) : rows;
  }, [boards.data, filter]);
  const shownTemplates = useMemo(
    () => listedTemplates(allTemplates, search),
    [allTemplates, search],
  );

  // The counts of All boards and No folder are known only when the whole list of that choice is
  // loaded (the server counts folders only).
  const wholeList = filter === 'all' && q === '' && boards.isSuccess && !boards.hasNextPage;
  const chips = useMemo(
    () =>
      folderChips(folderList, {
        all: wholeList && folder === 'all' ? items.length : undefined,
        none: wholeList && folder === 'none' ? items.length : undefined,
      }),
    [folderList, wholeList, folder, items.length],
  );

  const pending = templatesView ? templates.isPending : boards.isPending;
  const failed = templatesView ? templates.isError : boards.isError;
  const count = templatesView ? shownTemplates.length : items.length;
  const retry = () => {
    void (templatesView ? templates.refetch() : boards.refetch());
  };

  return (
    <div className="flex flex-col gap-4 px-5 pt-4 pb-7">
      <ViewBarSlot placement="end">
        <p className="min-w-0 max-w-[50vw] truncate text-sm text-fg-3 max-[1120px]:hidden">
          {pending || failed ? '' : boardsSubtitle(count)}
        </p>
      </ViewBarSlot>
      <div className="flex flex-wrap items-center gap-2.5">
        <div
          role="group"
          aria-label="Filter"
          className="inline-flex rounded-md border border-line bg-sunken p-0.5"
        >
          {FILTERS.map((f) => (
            <button
              key={f.value}
              type="button"
              aria-pressed={filter === f.value}
              onClick={() => {
                setFilter(f.value);
              }}
              className={
                filter === f.value
                  ? 'inline-flex h-5.5 cursor-pointer items-center rounded-sm bg-surface px-2.5 text-sm font-medium text-fg shadow-[0_0_0_1px_var(--line),0_1px_2px_oklch(0_0_0/0.06)]'
                  : 'inline-flex h-5.5 cursor-pointer items-center rounded-sm px-2.5 text-sm font-medium text-fg-2 hover:text-fg'
              }
            >
              {f.label}
            </button>
          ))}
        </div>
        <Input
          value={search}
          placeholder="Search boards"
          aria-label="Search boards"
          autoComplete="off"
          className="w-60"
          onChange={(event) => {
            setSearch(event.target.value);
          }}
        />
        <select
          aria-label="Sort boards"
          value={sort}
          disabled={templatesView}
          className="h-control rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50"
          onChange={(event) => {
            setSort(event.target.value as BoardSort);
          }}
        >
          {SORTS.map((s) => (
            <option key={s.value} value={s.value}>
              {s.label}
            </option>
          ))}
        </select>
        <span className="flex-1" />
        <Button
          variant="primary"
          disabled={actions.writeState.disabled}
          title={actions.writeState.label ?? undefined}
          onClick={() => {
            onPickerChange(true);
          }}
        >
          <Icon icon={Plus} size={14} />
          New board
        </Button>
      </div>

      {!templatesView && folders.isSuccess && (
        <FolderBar
          folders={folderList}
          chips={chips}
          value={folder}
          onChange={setFolder}
          writeDisabled={actions.writeState.disabled}
          writeLabel={actions.writeState.label}
        />
      )}

      {pending && (
        <p role="status" className="px-4 py-7 text-center text-fg-3">
          {templatesView ? 'Loading templates…' : 'Loading boards…'}
        </p>
      )}
      {failed && (
        <p role="alert" className="px-4 py-7 text-center text-fg-2">
          Could not load {templatesView ? 'the templates' : 'the boards'}.{' '}
          <button type="button" className="underline" onClick={retry}>
            Retry
          </button>
        </p>
      )}
      {!pending && !failed && count === 0 && (
        <p className="px-4 py-7 text-center text-fg-3">{emptyText(filter, search, folder)}</p>
      )}
      {!pending && !failed && count > 0 && (
        <div className="grid grid-cols-[repeat(auto-fill,minmax(236px,1fr))] gap-3.5">
          {templatesView
            ? shownTemplates.map((t) => (
                <TemplateCard
                  key={t.id}
                  template={t}
                  disabled={actions.createPending || actions.writeState.disabled}
                  onUse={(template) => {
                    actions.createBoard({ template: template.id });
                  }}
                />
              ))
            : items.map((b) => (
                <BoardCard
                  key={b.key}
                  board={b}
                  preview={previewFor(b, allTemplates)}
                  starDisabled={actions.writeState.disabled}
                  onToggleStar={actions.toggleStar}
                  folders={folders.isSuccess ? folderList : undefined}
                  showFolder={folder === 'all'}
                />
              ))}
        </div>
      )}
      {!templatesView && !pending && !failed && boards.hasNextPage && (
        <div className="flex justify-center">
          <Button
            variant="ghost"
            disabled={boards.isFetchingNextPage}
            onClick={() => {
              void boards.fetchNextPage();
            }}
          >
            {boards.isFetchingNextPage ? 'Loading…' : 'Load more'}
          </Button>
        </div>
      )}
      {pickerOpen && (
        <TemplatePicker
          onClose={() => {
            onPickerChange(false);
          }}
        />
      )}
    </div>
  );
}

/** What an empty grid says. A search or a filter that matches nothing reads as the mockup does. */
function emptyText(filter: BoardFilter, search: string, folder: FolderChoice): string {
  if (search.trim() !== '' || folder !== 'all') return 'No boards match.';
  if (filter === 'starred') return 'No starred boards yet.';
  if (filter === 'mine') return 'You have no boards yet.';
  if (filter === 'templates') return 'No templates.';
  return 'No boards yet. Use New board to start one.';
}
