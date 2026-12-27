import { useLayoutEffect, useState, type RefObject } from 'react';

/**
 * How far the tree's rows start below the top of the element that scrolls them: the height of what
 * stands above them (the sidebar's Recents), kept as that grows. The virtualiser needs it to know
 * which rows are in view (`scrollMargin`). `above` is the ref of what stands above: a phone has no
 * such element, so it comes and goes as the window crosses that width.
 */
export function useRowsTop({
  scroller,
  rows,
}: {
  scroller: RefObject<HTMLElement | null>;
  rows: RefObject<HTMLElement | null>;
}): { top: number; above: (element: HTMLElement | null) => void } {
  const [top, setTop] = useState(0);
  const [header, setHeader] = useState<HTMLElement | null>(null);
  useLayoutEffect(() => {
    if (!header || !('ResizeObserver' in globalThis)) return;
    // The observer calls back once when it starts and then before each paint that changes the size.
    const observer = new ResizeObserver(() => {
      const outer = scroller.current;
      const inner = rows.current;
      if (!outer || !inner) return;
      setTop(
        inner.getBoundingClientRect().top - outer.getBoundingClientRect().top + outer.scrollTop,
      );
    });
    observer.observe(header);
    return () => {
      observer.disconnect();
    };
  }, [header, scroller, rows]);
  return { top, above: setHeader };
}
