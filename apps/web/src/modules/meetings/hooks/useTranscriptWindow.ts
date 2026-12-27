import { useVirtualRows } from '@wrapt/ui';
import { useCallback, useEffect, useState } from 'react';
import { resolveTableScroller } from '@/shell/sdk';

/** A transcript above this many lines mounts a window of them (ADR-0020). */
export const TRANSCRIPT_WINDOW_THRESHOLD = 200;

interface Layout {
  list: HTMLOListElement | null;
  /** The element that scrolls the list (the detail pane, `main` on phone), or null for the document. */
  scroller: HTMLElement | null;
  /** The list's top in the scroller's content: the header and tabs above it. */
  margin: number;
}

function marginOf(list: HTMLElement, scroller: HTMLElement | null): number {
  const top = list.getBoundingClientRect().top;
  if (!scroller) return Math.max(0, top + globalThis.window.scrollY);
  return Math.max(
    0,
    top - scroller.getBoundingClientRect().top + scroller.scrollTop - scroller.clientTop,
  );
}

/**
 * The window of transcript lines: finds the scroller of the `<ol>`, tracks the content above the
 * list as `scrollMargin`, and mounts a window above 200 lines. `located` says the scroller is known,
 * so a scroll to a line can be made.
 */
export function useTranscriptWindow({
  count,
  estimateSize = 56,
  activeIndex,
  pinned,
  getItemKey,
}: {
  count: number;
  estimateSize?: number;
  /** The line being played or linked: it stays mounted. */
  activeIndex: number | undefined;
  /** Lines holding a draft (a speaker being renamed): they stay mounted. */
  pinned: readonly number[];
  getItemKey: (index: number) => number | string;
}) {
  const [layout, setLayout] = useState<Layout>({ list: null, scroller: null, margin: 0 });
  const { list, scroller, margin } = layout;
  const listRef = useCallback((element: HTMLOListElement | null) => {
    if (!element) return;
    const found = resolveTableScroller(element);
    setLayout({ list: element, scroller: found, margin: marginOf(element, found) });
  }, []);
  useEffect(() => {
    if (!list || !('ResizeObserver' in globalThis)) return;
    const observer = new ResizeObserver(() => {
      // The layout may have changed (a phone turned): look for the scroller again.
      const found = resolveTableScroller(list);
      const next = marginOf(list, found);
      setLayout((previous) =>
        previous.margin === next && previous.scroller === found
          ? previous
          : { ...previous, scroller: found, margin: next },
      );
    });
    observer.observe(list);
    observer.observe(scroller ?? document.body);
    return () => {
      observer.disconnect();
    };
  }, [list, scroller]);

  const rows = useVirtualRows({
    count,
    threshold: TRANSCRIPT_WINDOW_THRESHOLD,
    estimateSize: () => estimateSize,
    measure: true,
    scrollMargin: margin,
    getItemKey,
    pinned,
    ...(scroller ? { getScrollElement: () => scroller } : { scroll: 'window' as const }),
    ...(activeIndex === undefined ? {} : { activeIndex }),
  });
  return { listRef, list, located: list !== null, margin, rows };
}
