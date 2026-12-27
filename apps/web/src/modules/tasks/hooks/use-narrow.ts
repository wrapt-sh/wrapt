import { useLayoutEffect, useState, type RefObject } from 'react';
import { usePhoneLayout } from '@/shell/sdk';

/** Below this the rail would squeeze the work (mockup `@container tv (max-width: 719px)`). */
export const NARROW = 720;

/**
 * Whether the task view has room for one column only. It reads the view's own width, so the page
 * beside an open sidebar is narrow before the window is phone-sized; until it is measured (and in
 * jsdom, which has no layout) the shell's phone breakpoint decides.
 */
export function useNarrow(ref: RefObject<HTMLElement | null>): boolean {
  const phone = usePhoneLayout();
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element || typeof ResizeObserver === 'undefined') return;
    const measure = () => {
      setWidth(element.offsetWidth);
    };
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(element);
    return () => {
      observer.disconnect();
    };
  }, [ref]);
  return width === 0 ? phone : width < NARROW;
}
