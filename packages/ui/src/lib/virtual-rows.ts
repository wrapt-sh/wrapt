import { useCallback } from 'react';
import {
  defaultRangeExtractor,
  observeWindowOffset,
  observeWindowRect,
  useVirtualizer,
  windowScroll,
  type Range,
  type VirtualizerOptions,
} from '@tanstack/react-virtual';

export type VirtualAlign = 'start' | 'center' | 'end' | 'auto';

export interface VirtualRowsOptions {
  count: number;
  /** The scroller. Ignored when `scroll` is `'window'`. */
  getScrollElement?: () => HTMLElement | null;
  estimateSize: (index: number) => number;
  threshold?: number;
  activeIndex?: number;
  overscan?: number;
  /** Attach measureElement to rows with data-index when their heights vary. */
  measure?: boolean;
  /** Height of the content above the rows inside the same scroller (a page header above a table). */
  scrollMargin?: number;
  /** `'window'` scrolls the document instead of an element. */
  scroll?: 'element' | 'window';
  /** Stable row keys, so measured heights survive a changed list. Defaults to the index. */
  getItemKey?: (index: number) => number | string;
  /** Extra indexes that stay mounted when scrolled away (rows holding drafts or focus). */
  pinned?: readonly number[];
}

export interface VirtualRow {
  index: number;
  key: number | string | bigint;
  start: number;
  size: number;
}

export interface VirtualRowsResult {
  virtual: boolean;
  items: VirtualRow[];
  totalSize: number;
  scrollToIndex: (index: number, options?: { align?: VirtualAlign }) => void;
  measureElement: (element: HTMLElement | null) => void;
}

type ObserveRect = VirtualizerOptions<HTMLElement, HTMLElement>['observeElementRect'];
type ObserveOffset = VirtualizerOptions<HTMLElement, HTMLElement>['observeElementOffset'];
type ScrollTo = VirtualizerOptions<HTMLElement, HTMLElement>['scrollToFn'];

// The document scroller is a Window, not an HTMLElement; the virtualiser's own window hook does the same cast.
const windowObservers = {
  getScrollElement: () => globalThis.window as unknown as HTMLElement,
  observeElementRect: observeWindowRect as unknown as ObserveRect,
  observeElementOffset: observeWindowOffset as unknown as ObserveOffset,
  scrollToFn: windowScroll as unknown as ScrollTo,
};

/** All rows through 200; above that, a window that always includes the focused row. */
export function useVirtualRows({
  count,
  getScrollElement,
  estimateSize,
  threshold = 200,
  activeIndex,
  overscan = 5,
  measure = false,
  scrollMargin = 0,
  scroll = 'element',
  getItemKey,
  pinned,
}: VirtualRowsOptions): VirtualRowsResult {
  const virtual = count > threshold;
  const rangeExtractor = useCallback(
    (range: Range) => {
      if (!virtual) return Array.from({ length: count }, (_, index) => index);
      const indexes = defaultRangeExtractor(range);
      const before = indexes.length;
      const keep = (index: number) => {
        if (index >= 0 && index < count && !indexes.includes(index)) {
          indexes.push(index);
        }
      };
      if (activeIndex !== undefined) keep(activeIndex);
      pinned?.forEach(keep);
      if (indexes.length > before) indexes.sort((a, b) => a - b);
      return indexes;
    },
    [activeIndex, count, pinned, virtual],
  );
  const scrollers =
    scroll === 'window' ? windowObservers : { getScrollElement: getScrollElement ?? (() => null) };
  // TanStack Virtual is deliberately read on every render; never memoize its mutable instance.
  // eslint-disable-next-line react-hooks/incompatible-library
  const rows = useVirtualizer<HTMLElement, HTMLElement>({
    count,
    ...scrollers,
    estimateSize,
    overscan,
    rangeExtractor,
    scrollMargin,
    ...(getItemKey ? { getItemKey } : {}),
    initialRect: { width: 0, height: 1 },
  });
  const totalSize = rows.getTotalSize();
  const mounted = rows.getVirtualItems();
  // A hidden/unmounted scroll container has no range. Small lists still render every row.
  let start = scrollMargin;
  const items = virtual
    ? mounted
    : Array.from({ length: count }, (_, index) => {
        const key = getItemKey ? getItemKey(index) : index;
        const size = rows.itemSizeCache.get(key) ?? estimateSize(index);
        const item = { index, key, start, size };
        start += size;
        return item;
      });
  return {
    virtual,
    items,
    totalSize,
    scrollToIndex: (index, options) => {
      rows.scrollToIndex(index, options?.align ? { align: options.align } : undefined);
    },
    measureElement: (element) => {
      if (measure) rows.measureElement(element);
    },
  };
}
