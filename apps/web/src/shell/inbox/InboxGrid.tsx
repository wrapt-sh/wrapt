import { useVirtualRows } from '@wrapt/ui';
import { useCallback, useLayoutEffect, useRef, useState, type KeyboardEvent } from 'react';
import { useShortcuts, useShortcutScope } from '@/shell/keyboard/hooks';
import { usePhoneLayout } from '@/shell/frame/use-phone-layout';
import { inboxRowHeight } from './row-height';
import { InboxRow, type InboxRowHandlers } from './InboxRow';
import type { InboxRow as Row } from './rows';
import type { ForwardAction } from './api';
import type { SeenTracker } from './seen';

export interface InboxGridProps {
  rows: readonly Row[];
  selection: ReadonlySet<string>;
  seen: SeenTracker;
  onToggle: (key: string, range?: boolean) => void;
  onClear: () => void;
  onAction: (action: ForwardAction, row?: Row, until?: Date) => void;
  onOpen: (row: Row) => void;
  onPeek: (row: Row) => void;
  onPrimary: (row: Row) => void;
  onSnooze: (row: Row | undefined) => void;
  onFirstVisible: (key: string | undefined) => void;
  scrollRef: React.RefObject<HTMLDivElement | null>;
  detailKey?: string | undefined;
}
export function InboxGrid({
  rows,
  selection,
  seen,
  onToggle,
  onClear,
  onAction,
  onOpen,
  onPeek,
  onPrimary,
  onSnooze,
  onFirstVisible,
  scrollRef,
  detailKey,
}: InboxGridProps) {
  const gridRef = useRef<HTMLDivElement>(null);
  const [focus, setFocus] = useState<{ key: string | undefined; column: number }>({
    key: undefined,
    column: 1,
  });
  const index = Math.max(
    0,
    rows.findIndex((row) => row.key === focus.key),
  );
  const rowHeight = inboxRowHeight(usePhoneLayout());
  const virtual = useVirtualRows({
    count: rows.length,
    getScrollElement: () => scrollRef.current,
    estimateSize: () => rowHeight,
    activeIndex: index,
  });
  // One handlers object for the grid's life, so a memoised row skips a render that is not its own
  // (a `J` press re-renders the two rows whose focus changed). It calls the latest props.
  const latest = useRef({ onToggle, onOpen, onPeek, onPrimary, onAction });
  useLayoutEffect(() => {
    latest.current = { onToggle, onOpen, onPeek, onPrimary, onAction };
  });
  const [handlers] = useState<InboxRowHandlers>(() => ({
    focus: (row, column) => {
      setFocus((current) =>
        current.key === row.key && current.column === column ? current : { key: row.key, column },
      );
    },
    select: (row, range) => {
      latest.current.onToggle(row.key, range);
    },
    open: (row) => {
      latest.current.onOpen(row);
    },
    peek: (row) => {
      latest.current.onPeek(row);
    },
    primary: (row) => {
      latest.current.onPrimary(row);
    },
    action: (row, action, until) => {
      latest.current.onAction(action, row, until);
    },
  }));
  const pendingFocus = useRef(false);
  const hadGridFocus = useRef(false);
  const previousIndex = useRef(0);
  const focusCell = useCallback(
    (rowIndex: number, column: number) => {
      const row = rows[Math.max(0, Math.min(rows.length - 1, rowIndex))];
      if (!row) return;
      setFocus({ key: row.key, column });
      pendingFocus.current = true;
      virtual.scrollToIndex(rowIndex);
    },
    [rows, virtual],
  );
  useLayoutEffect(() => {
    if (
      focus.key &&
      !rows.some((row) => row.key === focus.key) &&
      hadGridFocus.current &&
      rows.length
    ) {
      focusCell(Math.min(previousIndex.current, rows.length - 1), focus.column);
      return;
    }
    previousIndex.current = index;
    if (!pendingFocus.current) return;
    const row = gridRef.current?.querySelectorAll<HTMLElement>('[role=row]');
    const element = [...(row ?? [])]
      .find((element) => element.dataset.rowKey === rows[index]?.key)
      ?.querySelector<HTMLElement>(`[data-column="${String(focus.column)}"]`);
    (element?.querySelector<HTMLElement>('button,[role=checkbox]') ?? element)?.focus();
    pendingFocus.current = false;
  });
  // Reconcile elements without restarting dwell or clearing unread suppression on a rerender.
  const observation = useRef<
    | { observer: IntersectionObserver; elements: Map<Element, { key: string; id: string }> }
    | undefined
  >(undefined);
  useLayoutEffect(() => {
    const root = scrollRef.current;
    if (!root || typeof IntersectionObserver === 'undefined') return;
    const elements = new Map<Element, { key: string; id: string }>();
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          const row = elements.get(entry.target);
          if (!row) continue;
          const { key, id } = row;
          if (entry.isIntersecting && entry.intersectionRatio >= 0.5) {
            seen.visible(key, id);
          } else {
            seen.hidden(key);
          }
        }
      },
      { root, threshold: 0.5 },
    );
    observation.current = { observer, elements };
    return () => {
      observer.disconnect();
      for (const { key } of elements.values()) seen.hidden(key);
      observation.current = undefined;
    };
  }, [seen, scrollRef]);
  useLayoutEffect(() => {
    const current = observation.current;
    if (!current) return;
    const rendered = new Set(scrollRef.current?.querySelectorAll<HTMLElement>('[data-row-key]'));
    for (const [element, previous] of current.elements) {
      const changed = element instanceof HTMLElement && element.dataset.itemId !== previous.id;
      if (!rendered.has(element as HTMLElement) || changed) {
        current.observer.unobserve(element);
        current.elements.delete(element);
        seen.hidden(previous.key);
      }
    }
    for (const element of rendered) {
      const key = element.dataset.rowKey,
        id = element.dataset.itemId;
      if (key && id && !current.elements.has(element)) {
        current.elements.set(element, { key, id });
        current.observer.observe(element);
      }
    }
  });
  const previousDetail = useRef<string | undefined>(undefined);
  useLayoutEffect(() => {
    if (detailKey && detailKey !== previousDetail.current) {
      const index = rows.findIndex((row) => row.key === detailKey);
      if (index >= 0) {
        virtual.scrollToIndex(index);
        previousDetail.current = detailKey;
      }
    }
  }, [detailKey, rows, virtual]);
  function move(delta: number, range = false) {
    const next = Math.max(0, Math.min(rows.length - 1, index + delta));
    if (range && rows[next]) {
      if (rows[index] && !selection.size) onToggle(rows[index].key);
      onToggle(rows[next].key, true);
    }
    focusCell(next, focus.column);
  }
  const isGridFocused = () =>
    !!document.activeElement?.closest('[role=grid][aria-label="Inbox items"]');
  useShortcutScope('list:inbox');
  useShortcuts([
    {
      id: 'shell.inbox.j',
      keys: 'j',
      label: 'Next item',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        move(1);
      },
    },
    {
      id: 'shell.inbox.k',
      keys: 'k',
      label: 'Previous item',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        move(-1);
      },
    },
    {
      id: 'shell.inbox.shift+j',
      keys: 'shift+j',
      label: 'Extend selection down',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        move(1, true);
      },
    },
    {
      id: 'shell.inbox.shift+k',
      keys: 'shift+k',
      label: 'Extend selection up',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        move(-1, true);
      },
    },
    {
      id: 'shell.inbox.e',
      keys: 'e',
      label: 'Mark done',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        onAction('done', rows[index]);
      },
    },
    {
      id: 'shell.inbox.h',
      keys: 'h',
      label: 'Snooze',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        onSnooze(rows[index]);
      },
    },
    {
      id: 'shell.inbox.u',
      keys: 'u',
      label: 'Toggle read',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        onAction(rows[index]?.item.seen_at == null ? 'seen' : 'unread', rows[index]);
      },
    },
    {
      id: 'shell.inbox.x',
      keys: 'x',
      label: 'Select item',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        const row = rows[index];
        if (row) onToggle(row.key);
      },
    },
    {
      id: 'shell.inbox.esc',
      keys: 'esc',
      label: 'Clear selection',
      scope: 'list:inbox',
      group: 'Inbox',
      when: isGridFocused,
      run: () => {
        onClear();
      },
    },
  ]);

  function keyDown(event: KeyboardEvent) {
    if (event.altKey || event.ctrlKey || event.metaKey || event.nativeEvent.isComposing) return;
    const handlers: Record<string, () => void> = {
      ArrowDown: () => {
        move(1);
      },
      ArrowUp: () => {
        move(-1);
      },
      ArrowLeft: () => {
        focusCell(index, Math.max(0, focus.column - 1));
      },
      ArrowRight: () => {
        focusCell(index, Math.min(3, focus.column + 1));
      },
      Home: () => {
        focusCell(index, 0);
      },
      End: () => {
        focusCell(index, 3);
      },
    };
    if (handlers[event.key]) {
      event.preventDefault();
      handlers[event.key]?.();
    } else if (focus.column === 1 && (event.key === 'Enter' || event.key === ' ')) {
      event.preventDefault();
      const row = rows[index];
      if (row) (event.key === 'Enter' ? onOpen : onPeek)(row);
    }
  }
  return (
    <div
      ref={scrollRef}
      className="h-[calc(100dvh-250px)] min-h-60 overflow-y-auto"
      onScroll={(event) => {
        const next = Math.max(0, Math.floor(event.currentTarget.scrollTop / rowHeight));
        onFirstVisible(rows[next]?.key);
      }}
    >
      <div
        ref={gridRef}
        role="grid"
        tabIndex={-1}
        aria-label="Inbox items"
        aria-multiselectable="true"
        aria-rowcount={rows.length}
        aria-colcount={4}
        onKeyDown={keyDown}
        onFocusCapture={() => {
          hadGridFocus.current = true;
        }}
        onBlurCapture={(event) => {
          if (event.relatedTarget && !event.currentTarget.contains(event.relatedTarget))
            hadGridFocus.current = false;
        }}
        className="relative"
        style={virtual.virtual ? { height: virtual.totalSize } : undefined}
      >
        {virtual.items.map(({ index: rowIndex, start }) => {
          const row = rows[rowIndex];
          return (
            row && (
              <InboxRow
                key={row.key}
                row={row}
                index={rowIndex}
                selected={selection.has(row.key)}
                hasSelection={selection.size > 0}
                focusedColumn={rowIndex === index ? focus.column : undefined}
                top={virtual.virtual ? start : undefined}
                handlers={handlers}
              />
            )
          );
        })}
      </div>
    </div>
  );
}
