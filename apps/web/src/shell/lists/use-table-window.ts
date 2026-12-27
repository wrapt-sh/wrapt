import { useVirtualRows, type VirtualAlign } from '@wrapt/ui';
import { useCallback, useEffect, useState, type Ref } from 'react';

/** Rows through this many stay in the natural table flow (ADR-0020). */
export const TABLE_WINDOW_THRESHOLD = 200;

export interface TableWindowOptions {
  /** Number of body rows (not counting the header). */
  count: number;
  /** Estimated row height in px before a row is measured. */
  estimateSize?: number;
  /** The opened or keyboard-focused row; it stays mounted. */
  activeIndex?: number;
  /** More rows to keep mounted (rows holding a draft or focus). */
  pinned?: readonly number[];
  /** Stable key per row, so measured heights survive "Load more" and sorting. */
  getItemKey?: (index: number) => number | string;
  overscan?: number;
  threshold?: number;
}

export type TableWindowEntry =
  | { kind: 'row'; index: number; key: number | string | bigint }
  | { kind: 'spacer'; key: string; height: number };

export interface TableWindowRowProps {
  ref?: Ref<HTMLTableRowElement>;
  'data-index'?: number;
  'aria-rowindex': number;
}

export interface TableWindowTableProps {
  ref: (table: HTMLTableElement | null) => void;
  'aria-rowcount': number;
}

export interface TableWindow {
  /** More rows than the threshold: only a window is mounted. */
  virtual: boolean;
  /** What to render in the body, in order: rows and, between omitted intervals, spacer rows. */
  entries: TableWindowEntry[];
  /** Height of the spacer before the first mounted row. */
  padTop: number;
  /** Height of the spacer after the last mounted row. */
  padBottom: number;
  /** Props for the `<table>`; `total` defaults to the body rows plus one header row. */
  tableProps: (total?: number) => TableWindowTableProps;
  /** Props for the `<tr>` of body row `index`. */
  rowProps: (index: number) => TableWindowRowProps;
  scrollToIndex: (index: number, options?: { align?: VirtualAlign }) => void;
}

interface Layout {
  table: HTMLTableElement | null;
  /** The element that scrolls the table, or null for the document. */
  scroller: HTMLElement | null;
  margin: number;
}

const SCROLLS = /auto|scroll/;

/** An explicit height limit on the element itself, as a scroll region sets it. */
function isConstrained(element: HTMLElement): boolean {
  const { height, maxHeight } = element.style;
  if (maxHeight !== '' && maxHeight !== 'none') return true;
  if (height !== '' && height !== 'auto') return true;
  const computed = getComputedStyle(element).maxHeight;
  return computed !== 'none' && computed !== '';
}

/**
 * The element that scrolls the table's rows at the current layout: `main#main` on phone, or an ancestor
 * (such as one marked `data-page-scroll`) that scrolls and has a height limit or really overflows. A pane
 * that grows with its content (a detail pane below the desktop breakpoint) never scrolls, so it is
 * skipped and the next scroller up is used. A `Panel` wrapper (`overflow-x-auto` makes its computed
 * overflow-y `auto` too, with no height of its own) is not a scroller. Otherwise the document scrolls.
 */
export function resolveTableScroller(table: HTMLElement): HTMLElement | null {
  let parent = table.parentElement;
  while (parent) {
    const scrolls = SCROLLS.test(getComputedStyle(parent).overflowY);
    if (scrolls) {
      if (parent.id === 'main' && parent.tagName === 'MAIN') return parent;
      if (isConstrained(parent) || parent.scrollHeight > parent.clientHeight + 1) return parent;
    }
    parent = parent.parentElement;
  }
  return null;
}

/** The top of the first body, in the scroller's content coordinates. */
function marginOf(table: HTMLTableElement, scroller: HTMLElement | null): number {
  const body = table.tBodies.item(0) ?? table;
  const top = body.getBoundingClientRect().top;
  if (!scroller) return Math.max(0, top + globalThis.window.scrollY);
  return Math.max(
    0,
    top - scroller.getBoundingClientRect().top + scroller.scrollTop - scroller.clientTop,
  );
}

const headerCells = (table: HTMLTableElement) =>
  Array.from(
    table.querySelectorAll<HTMLElement>('thead > tr:first-child > th, thead > tr:first-child > td'),
  );

/** Freezes the header cell widths and fixes the layout; returns the undo. Re-captures on a width change. */
function freezeColumns(table: HTMLTableElement): () => void {
  let applied = false;
  const clear = () => {
    if (!applied) return;
    applied = false;
    table.style.tableLayout = '';
    for (const cell of headerCells(table)) cell.style.width = '';
  };
  let width = -1;
  const capture = () => {
    clear();
    width = table.getBoundingClientRect().width;
    const measured = headerCells(table).map((cell) => ({
      cell,
      width: cell.getBoundingClientRect().width,
    }));
    for (const item of measured) item.cell.style.width = `${String(item.width)}px`;
    table.style.tableLayout = 'fixed';
    applied = true;
  };
  capture();
  if (!('ResizeObserver' in globalThis)) return clear;
  const observer = new ResizeObserver(() => {
    if (Math.abs(table.getBoundingClientRect().width - width) > 0.5) capture();
  });
  observer.observe(table);
  return () => {
    observer.disconnect();
    clear();
  };
}

/**
 * Mount a window of a long `<table>` body (ADR-0020: lists over 200 rows are virtualised).
 *
 * Spacer rows, not absolute positioning, keep the native table layout, `border-collapse` and sticky headers.
 * At or below the threshold the markup is today's (plus harmless `aria-rowcount` and `aria-rowindex`).
 * Above it, column widths are captured from the header cells and the table goes `table-layout: fixed`,
 * so columns do not jump as rows come and go.
 */
export function useTableWindow({
  count,
  estimateSize = 40,
  activeIndex,
  pinned,
  getItemKey,
  overscan,
  threshold = TABLE_WINDOW_THRESHOLD,
}: TableWindowOptions): TableWindow {
  const [layout, setLayout] = useState<Layout>({ table: null, scroller: null, margin: 0 });
  const { table, scroller, margin } = layout;
  const tableRef = useCallback((element: HTMLTableElement | null) => {
    if (!element) return;
    const found = resolveTableScroller(element);
    setLayout({ table: element, scroller: found, margin: marginOf(element, found) });
  }, []);
  useEffect(() => {
    if (!table || !('ResizeObserver' in globalThis)) return;
    const observer = new ResizeObserver(() => {
      // The layout may have changed (a phone turned): look for the scroller again.
      const found = resolveTableScroller(table);
      const next = marginOf(table, found);
      setLayout((previous) =>
        previous.margin === next && previous.scroller === found
          ? previous
          : { ...previous, scroller: found, margin: next },
      );
    });
    observer.observe(table);
    observer.observe(scroller ?? document.body);
    return () => {
      observer.disconnect();
    };
  }, [table, scroller]);

  const rows = useVirtualRows({
    count,
    threshold,
    estimateSize: () => estimateSize,
    measure: true,
    scrollMargin: margin,
    ...(scroller ? { getScrollElement: () => scroller } : { scroll: 'window' as const }),
    ...(activeIndex === undefined ? {} : { activeIndex }),
    ...(pinned ? { pinned } : {}),
    ...(getItemKey ? { getItemKey } : {}),
    ...(overscan === undefined ? {} : { overscan }),
  });
  const { virtual } = rows;

  // Stable columns: above the threshold, freeze the header cell widths.
  useEffect(() => {
    if (!table || !virtual) return;
    return freezeColumns(table);
  }, [table, virtual]);

  const entries: TableWindowEntry[] = [];
  let padTop = 0;
  let padBottom = 0;
  if (!virtual) {
    for (const item of rows.items) entries.push({ kind: 'row', index: item.index, key: item.key });
  } else {
    // A spacer for every omitted interval: the range may be non-contiguous (pinned and active rows).
    let cursor = margin;
    let spacers = 0;
    const gap = (height: number) => {
      if (height < 1) return 0;
      entries.push({ kind: 'spacer', key: `spacer-${String(spacers++)}`, height });
      return height;
    };
    rows.items.forEach((item, position) => {
      const height = gap(item.start - cursor);
      if (position === 0) padTop = height;
      entries.push({ kind: 'row', index: item.index, key: item.key });
      cursor = item.start + item.size;
    });
    padBottom = gap(rows.totalSize + margin - cursor);
    if (rows.items.length === 0) padTop = padBottom;
  }

  return {
    virtual,
    entries,
    padTop,
    padBottom,
    tableProps: (total = count + 1) => ({ ref: tableRef, 'aria-rowcount': total }),
    rowProps: (index) => ({
      'aria-rowindex': index + 2,
      ...(virtual ? { ref: rows.measureElement, 'data-index': index } : {}),
    }),
    scrollToIndex: rows.scrollToIndex,
  };
}
