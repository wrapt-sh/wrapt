import { DARK_THEME, LIGHT_THEME, type Theme } from '@wrapt/board-engine';
import { useSyncExternalStore } from 'react';

/** Whether the app shows its dark theme (`data-theme` on the root, else the system setting). */
function readIsDark(): boolean {
  if (typeof document === 'undefined') return false;
  const preference = document.documentElement.getAttribute('data-theme');
  if (preference === 'dark') return true;
  if (preference === 'light') return false;
  return typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: dark)').matches;
}

function subscribe(listener: () => void): () => void {
  if (typeof document === 'undefined') return () => undefined;
  const observer = new MutationObserver(listener);
  observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  const media =
    typeof matchMedia === 'function' ? matchMedia('(prefers-color-scheme: dark)') : null;
  media?.addEventListener('change', listener);
  return () => {
    observer.disconnect();
    media?.removeEventListener('change', listener);
  };
}

export function useIsDark(): boolean {
  return useSyncExternalStore(subscribe, readIsDark, () => false);
}

/** The engine's painter theme for the canvas, following the app's theme. */
export function useCanvasTheme(): Theme {
  return useIsDark() ? DARK_THEME : LIGHT_THEME;
}
