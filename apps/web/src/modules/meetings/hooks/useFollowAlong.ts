import { useEffect, useRef } from 'react';

/** How long after a person scrolls the transcript leaves the page alone (ADR-0024). */
export const FOLLOW_PAUSE_MS = 5000;

const SCROLL_KEYS = new Set(['PageUp', 'PageDown', 'Home', 'End', 'ArrowUp', 'ArrowDown', ' ']);

/**
 * "Follow along" for the transcript: it may move the page to the current line unless the person
 * scrolled in the last 5 s. Only their own input counts (wheel, touch, scroll keys on the page),
 * not the scrolling the transcript does itself. Returns a function to ask.
 */
export function useFollowAlong(): () => boolean {
  const last = useRef(Number.NEGATIVE_INFINITY);
  useEffect(() => {
    const touch = (): void => {
      last.current = Date.now();
    };
    const key = (event: KeyboardEvent): void => {
      const target = event.target;
      const page =
        target === document.body ||
        target === document.documentElement ||
        (target instanceof Element && !target.closest('input, textarea, select, button'));
      if (page && SCROLL_KEYS.has(event.key)) touch();
    };
    document.addEventListener('wheel', touch, { passive: true });
    document.addEventListener('touchmove', touch, { passive: true });
    document.addEventListener('keydown', key);
    return () => {
      document.removeEventListener('wheel', touch);
      document.removeEventListener('touchmove', touch);
      document.removeEventListener('keydown', key);
    };
  }, []);
  return () => Date.now() - last.current >= FOLLOW_PAUSE_MS;
}
