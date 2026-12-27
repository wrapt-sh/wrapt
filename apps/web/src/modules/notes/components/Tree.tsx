import { useVirtualRows } from '@wrapt/ui';
import { useNavigate } from '@tanstack/react-router';
import { usePhoneLayout } from '@/shell/sdk';
import {
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
} from 'react';
import { useNoteActions } from '../actions';
import {
  buildRows,
  isHeading,
  isNavigable,
  revealPath,
  type ItemRow,
  type PageRow,
  type TreeRow,
} from '../tree-model';
import { canEdit } from './access';
import { useSharedPages, useSpacePages } from '../tree-data';
import { useTreeUi, withRows } from '../tree-state';
import { MoveDialog } from './LazyDialogs';
import { pitchOf, rowDomId, StatusLine, TreeItem, type RowAction } from './TreeItem';
import { useRowsTop } from './use-rows-top';

/** The mockup's 14 px gap between sections. */
const SECTION_GAP = 14;
const TYPE_AHEAD_MS = 700;

const rowTitle = (row: TreeRow): string => {
  switch (row.kind) {
    case 'section':
      return row.title;
    case 'space':
      return row.space.name;
    case 'page':
      return row.node.title;
    case 'status':
      return row.text;
  }
};

/** What a screen reader hears: the lock of a restricted teamspace is said, not only drawn. */
const rowLabel = (row: TreeRow): string =>
  row.kind === 'space' && row.space.kind === 'restricted'
    ? `${row.space.name}, restricted`
    : rowTitle(row);

/**
 * The page tree (WK2b D4): the Teamspaces, Shared and Private sections, the teamspaces and the pages as
 * one WAI-ARIA tree with one tab stop. `aria-activedescendant` names the active row; the expanded
 * tree is flattened into rows and rendered through `useVirtualRows`, which keeps the active row in
 * the DOM and scrolls it into view. `aria-setsize` and `aria-posinset` come from the data, not from
 * the rendered window. `header` (the sidebar's Recents) scrolls with the rows, above them.
 */
export function Tree({
  currentKey,
  header,
  onNewTeamspace,
}: {
  currentKey: string | undefined;
  header?: ReactNode;
  onNewTeamspace?: () => void;
}) {
  const navigate = useNavigate();
  const phone = usePhoneLayout();
  const actions = useNoteActions();
  // The Move dialog offers every space's pages, so it needs every tree while it is open.
  const [moveFor, setMoveFor] = useState<PageRow | null>(null);
  const { spaces, pages, spacesStatus } = useSpacePages({ all: moveFor !== null });
  const { shared } = useSharedPages();
  const { ui, update } = useTreeUi();
  const { expansion, activeId } = ui;
  const setActiveId = useCallback(
    (id: string | null) => {
      update((previous) => ({ ...previous, activeId: id }));
    },
    [update],
  );
  const rows = useMemo(
    () => buildRows({ spaces, pages, shared, expansion }),
    [spaces, pages, shared, expansion],
  );

  const [editing, setEditing] = useState<{ id: string; mode: 'rename' | 'icon' } | null>(null);

  const scroller = useRef<HTMLDivElement | null>(null);
  const treeRef = useRef<HTMLDivElement | null>(null);
  const rowsRef = useRef<HTMLDivElement | null>(null);
  const { top: rowsTop, above } = useRowsTop({ scroller, rows: rowsRef });

  const activeIndex = useMemo(() => {
    const at = rows.findIndex((row) => row.id === activeId && isNavigable(row));
    return at >= 0 ? at : rows.findIndex(isNavigable);
  }, [rows, activeId]);
  const activeRow = activeIndex >= 0 ? rows[activeIndex] : undefined;

  const virtual = useVirtualRows({
    count: rows.length,
    getScrollElement: () => scroller.current,
    estimateSize: (index) => {
      const row = rows[index];
      if (!row) return 0;
      return pitchOf(row) + (index > 0 && isHeading(row) ? SECTION_GAP : 0);
    },
    activeIndex,
    overscan: 8,
    scrollMargin: rowsTop,
  });

  // --- the open page: its ancestors open, the row active and scrolled into view -------------
  const revealed = useRef<string | null>(null);
  const scrollTo = useRef<string | null>(null);
  /** The row just revealed: it is kept in view while the header above it loads, until she scrolls. */
  const keepInView = useRef<string | null>(null);
  const letGo = () => {
    keepInView.current = null;
  };
  useEffect(() => {
    if (!currentKey || revealed.current === currentKey) return;
    const open = revealPath({ spaces, pages, shared }, currentKey);
    if (open === null) return;
    revealed.current = currentKey;
    scrollTo.current = currentKey;
    update((previous) => ({
      ...previous,
      expansion: withRows(previous.expansion, open, true),
      activeId: currentKey,
    }));
  }, [currentKey, spaces, pages, shared, update]);
  const { scrollToIndex } = virtual;
  const lastTop = useRef(rowsTop);
  useEffect(() => {
    const moved = lastTop.current !== rowsTop;
    lastTop.current = rowsTop;
    const wanted = scrollTo.current ?? (moved ? keepInView.current : null);
    if (wanted === null) return;
    const at = rows.findIndex((row) => row.id === wanted);
    if (at < 0) return;
    scrollTo.current = null;
    keepInView.current = wanted;
    scrollToIndex(at);
  }, [rows, rowsTop, scrollToIndex]);

  // --- actions ------------------------------------------------------------------------------
  const roleOf = useCallback(
    (spaceId: string) => spaces.find((s) => s.id === spaceId)?.my_role ?? null,
    [spaces],
  );

  const toggle = useCallback(
    (row: ItemRow, open?: boolean) => {
      update((previous) => ({
        ...previous,
        expansion: withRows(previous.expansion, [row.id], open ?? !row.expanded),
      }));
    },
    [update],
  );

  const focusTree = useCallback(() => {
    treeRef.current?.focus({ preventScroll: true });
  }, []);

  const act = (row: ItemRow, action: RowAction) => {
    if (row.kind === 'section') {
      onNewTeamspace?.();
      return;
    }
    if (row.kind === 'space') {
      actions.createPage({ space_id: row.spaceId, title: 'Untitled' });
      return;
    }
    const key = row.node.key;
    setActiveId(row.id);
    switch (action) {
      case 'new-subpage':
        actions.createPage({ space_id: row.spaceId, parent: key, title: 'Untitled' });
        // The new page opens, so make sure the parent shows it.
        toggle(row, true);
        break;
      case 'rename':
      case 'icon':
        setEditing({ id: row.id, mode: action });
        break;
      case 'move':
        setMoveFor(row);
        break;
      case 'up':
        if (row.prevKey !== null) actions.nudgePage(key, { before: row.prevKey });
        break;
      case 'down':
        if (row.nextKey !== null) actions.nudgePage(key, { after: row.nextKey });
        break;
      case 'trash':
        actions.trashPage(key);
        break;
    }
  };

  // --- keyboard -----------------------------------------------------------------------------
  const typed = useRef({ text: '', timer: 0 });
  useEffect(
    () => () => {
      window.clearTimeout(typed.current.timer);
    },
    [],
  );

  const moveTo = (index: number) => {
    const row = rows[index];
    if (!row) return;
    setActiveId(row.id);
    scrollToIndex(index);
  };

  const step = (from: number, direction: 1 | -1): number => {
    for (let i = from + direction; i >= 0 && i < rows.length; i += direction) {
      const row = rows[i];
      if (row && isNavigable(row)) return i;
    }
    return from;
  };

  const typeAhead = (char: string) => {
    const state = typed.current;
    window.clearTimeout(state.timer);
    state.text += char.toLowerCase();
    state.timer = window.setTimeout(() => {
      state.text = '';
    }, TYPE_AHEAD_MS);
    // One character cycles through the matches after the active row; more narrow the current one.
    const from = state.text.length === 1 ? activeIndex + 1 : activeIndex;
    for (let n = 0; n < rows.length; n++) {
      const i = (from + n) % rows.length;
      const row = rows[i];
      if (row && isNavigable(row) && rowTitle(row).toLowerCase().startsWith(state.text)) {
        moveTo(i);
        return;
      }
    }
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.target !== event.currentTarget) return;
    if (event.metaKey || event.ctrlKey || event.altKey) return;
    const row = activeRow;
    if (!row || !isNavigable(row)) return;
    letGo();
    // Any other key ends the word being typed.
    if (event.key.length > 1) typed.current.text = '';
    const handled = ((): boolean => {
      switch (event.key) {
        case 'ArrowDown':
          moveTo(step(activeIndex, 1));
          return true;
        case 'ArrowUp':
          moveTo(step(activeIndex, -1));
          return true;
        case 'Home':
          moveTo(rows.findIndex(isNavigable));
          return true;
        case 'End':
          moveTo(rows.findLastIndex(isNavigable));
          return true;
        case 'ArrowRight':
          if (row.kind === 'page' && !row.expandable) return true;
          if (!row.expanded) toggle(row, true);
          else {
            const next = rows[activeIndex + 1];
            if (next && isNavigable(next) && next.parentId === row.id) moveTo(activeIndex + 1);
          }
          return true;
        case 'ArrowLeft':
          if (row.expanded && row.expandable) toggle(row, false);
          else if (row.parentId !== null) {
            const at = rows.findIndex((r) => r.id === row.parentId);
            if (at >= 0) moveTo(at);
          }
          return true;
        case 'Enter':
          if (row.kind === 'page') {
            void navigate({ to: '/notes/$key', params: { key: row.node.key } });
          } else toggle(row);
          return true;
        case 'F2':
          if (row.kind === 'page' && canEdit(row.node.role)) {
            setEditing({ id: row.id, mode: 'rename' });
          }
          return true;
        case 'ContextMenu':
          openMenu(row.id);
          return true;
        case 'F10':
          if (!event.shiftKey) return false;
          openMenu(row.id);
          return true;
        default:
          if (event.key.length === 1 && event.key !== ' ') {
            typeAhead(event.key);
            return true;
          }
          return false;
      }
    })();
    if (handled) event.preventDefault();
  };

  const openMenu = (id: string) => {
    document.getElementById(rowDomId(id))?.querySelector<HTMLElement>('[data-row-menu]')?.click();
  };

  const onRowClick = (event: MouseEvent<HTMLElement>, row: ItemRow) => {
    setActiveId(row.id);
    // Portalled menu items bubble here through React; only clicks on the row itself take focus.
    if (event.currentTarget.contains(event.target as Node)) {
      const target = event.target as HTMLElement;
      if (!target.closest('input')) focusTree();
    }
  };

  const writeLabel = actions.writeState.label;
  const finishEditing = () => {
    setEditing(null);
    focusTree();
  };

  const spacesLine =
    spacesStatus === 'pending' ? (
      <p className="px-2 text-sm text-fg-3">Loading pages…</p>
    ) : spacesStatus === 'error' ? (
      <p role="alert" className="px-2 text-sm text-bad-ink">
        Could not load the pages.
      </p>
    ) : null;
  const list = (
    <div
      ref={treeRef}
      role="tree"
      aria-label="Pages"
      aria-activedescendant={activeRow ? rowDomId(activeRow.id) : undefined}
      tabIndex={0}
      onKeyDown={onKeyDown}
      className={
        phone
          ? 'group/tree relative min-w-0 flex-1 overflow-x-auto overflow-y-hidden outline-none [scrollbar-width:none]'
          : 'group/tree relative outline-none'
      }
    >
      {phone && spacesLine}
      <div
        ref={rowsRef}
        className={phone ? 'flex w-max items-center gap-3 px-1 py-1' : undefined}
        style={phone ? undefined : { height: virtual.totalSize, position: 'relative' }}
      >
        {(phone
          ? rows.map((row, index) => ({ index, start: 0, size: 0, row }))
          : virtual.items.map((item) => ({
              ...item,
              // The virtualiser counts from the scroller's top; the rows are placed in their box.
              start: item.start - rowsTop,
              row: rows[item.index],
            }))
        ).map((item) => {
          const row = item.row;
          if (!row) return null;
          if (row.kind === 'status') {
            return (
              <div
                key={row.id}
                className={phone ? 'flex-none whitespace-nowrap' : undefined}
                style={
                  phone
                    ? undefined
                    : {
                        position: 'absolute',
                        top: 0,
                        left: 0,
                        right: 0,
                        height: item.size,
                        transform: `translateY(${String(item.start)}px)`,
                      }
                }
              >
                <StatusLine row={row} />
              </div>
            );
          }
          // Adding a teamspace is the dialog's matter. A page has a role of its own, which a share
          // can raise; its place (move, order, trash) is the space's matter.
          const place = row.kind === 'section' ? null : roleOf(row.spaceId);
          const role = row.kind === 'page' ? row.node.role : place;
          const online = !actions.writeState.disabled;
          const writable = row.kind === 'section' || (canEdit(role) && online);
          const reason =
            place === null
              ? 'You can read this page but not change it.'
              : 'You can read this teamspace but not change it.';
          return (
            <TreeItem
              key={row.id}
              row={row}
              title={rowTitle(row)}
              label={rowLabel(row)}
              active={activeRow?.id === row.id}
              current={row.kind === 'page' && row.id === currentKey}
              canWrite={writable}
              canMove={place === null ? null : canEdit(place) && online}
              disabledReason={
                row.kind === 'section' ? null : (writeLabel ?? (canEdit(role) ? null : reason))
              }
              editing={editing?.id === row.id ? editing.mode : null}
              start={item.start}
              size={item.size}
              strip={phone}
              onClick={(event) => {
                onRowClick(event, row);
              }}
              onToggle={() => {
                toggle(row);
              }}
              onAction={(action) => {
                act(row, action);
              }}
              onEditDone={finishEditing}
            />
          );
        })}
      </div>
    </div>
  );

  return (
    <>
      {phone ? (
        list
      ) : (
        <div
          ref={scroller}
          data-notes-scroller=""
          onWheel={letGo}
          onTouchMove={letGo}
          onPointerDown={letGo}
          className="relative max-h-[50dvh] min-h-24 overflow-y-auto px-2.5 pb-3.5 min-[860px]:max-h-none min-[860px]:min-h-0 min-[860px]:flex-1"
        >
          {/* Everything that stands above the rows: its height is where they start. */}
          <div ref={above}>
            {header}
            {spacesLine}
          </div>
          {list}
        </div>
      )}
      {moveFor && (
        <MoveDialog
          pageKey={moveFor.node.key}
          title={moveFor.node.title}
          fromSpaceId={moveFor.spaceId}
          spaces={spaces}
          pages={pages}
          onClose={() => {
            setMoveFor(null);
            focusTree();
          }}
        />
      )}
    </>
  );
}
