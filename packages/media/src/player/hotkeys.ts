import { useEffect, type RefObject } from 'react';
import type { MediaController } from './controller';

const EDITABLE = 'input, textarea, select, [contenteditable=""], [contenteditable="true"]';

/**
 * The player's keys (ADR-0024). They act only when focus is inside the player or on the page body,
 * never in a field, and never with a modifier (so the browser's and the shell's shortcuts stay).
 */
export function usePlayerHotkeys(
  controller: MediaController,
  root: RefObject<HTMLElement | null>,
  enabled: boolean,
): void {
  useEffect(() => {
    if (!enabled) return;
    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.defaultPrevented || event.ctrlKey || event.metaKey || event.altKey) return;
      const target = event.target instanceof Element ? event.target : null;
      if (target?.closest(EDITABLE)) return;
      const inPlayer = target !== null && root.current?.contains(target) === true;
      const onBody =
        target === null || target === document.body || target === document.documentElement;
      if (!inPlayer && !onBody) return;
      const key = event.key.length === 1 ? event.key.toLowerCase() : event.key;
      // A focused button handles Space itself.
      if ((key === ' ' || key === 'Enter') && target?.closest('button')) return;
      switch (key) {
        case ' ':
        case 'k':
          controller.toggle();
          break;
        case 'j':
          controller.skip(-10);
          break;
        case 'l':
          controller.skip(10);
          break;
        case 'ArrowLeft':
          controller.skip(-5);
          break;
        case 'ArrowRight':
          controller.skip(5);
          break;
        case '<':
          controller.stepRate(-1);
          break;
        case '>':
          controller.stepRate(1);
          break;
        case 'c':
          controller.toggleCaptions();
          break;
        case 'f':
          controller.toggleFullscreen();
          break;
        default:
          return;
      }
      event.preventDefault();
    };
    document.addEventListener('keydown', onKeyDown);
    return () => {
      document.removeEventListener('keydown', onKeyDown);
    };
  }, [controller, root, enabled]);
}
