import { useLayoutEffect, type RefObject } from 'react';

export interface FillViewportOptions {
  /** The least height in px; in a shorter window the page scrolls instead. */
  min?: number;
  /** Phone (OS3e): the frame ends where the app's scrolling `main` ends, above the tab bar. */
  phone?: boolean;
}

/** What the inset panel (`main`) keeps under its content on desktop: its bottom margin and border. */
function roomBelow(main: HTMLElement | null): number {
  if (!main) return 0;
  const style = getComputedStyle(main);
  return (
    (Number.parseFloat(style.marginBottom) || 0) + (Number.parseFloat(style.borderBottomWidth) || 0)
  );
}

/**
 * Sizes a frame to the rest of the viewport, so its columns each scroll inside their own pane and
 * the page does not scroll (the mockup's `.threads`, `.notes`, `.split`, `.meet` and `.bd`). The
 * height is written to `property`, a custom property the frame's classes read. The frame's top is
 * read from the document, so a banner above the panel is accounted for; the body's size changing (a
 * banner appearing) fits it again.
 */
export function useFillViewport(
  ref: RefObject<HTMLElement | null>,
  property: `--${string}`,
  { min = 320, phone = false }: FillViewportOptions = {},
): void {
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const main = el.closest('main');
    const scroller = phone ? main : null;
    const fit = (): void => {
      const room = scroller
        ? scroller.getBoundingClientRect().bottom - el.getBoundingClientRect().top
        : window.innerHeight - (el.getBoundingClientRect().top + window.scrollY) - roomBelow(main);
      el.style.setProperty(property, `${String(Math.max(min, room))}px`);
    };
    fit();
    window.addEventListener('resize', fit);
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(fit);
    observer?.observe(scroller ?? document.body);
    return () => {
      window.removeEventListener('resize', fit);
      observer?.disconnect();
    };
  }, [ref, property, min, phone]);
}
