import type { Theme } from '@wrapt/plugin-panel-sdk';
import { useSyncExternalStore } from 'react';

/** The theme the app shows: `data-theme` on the root, else the system setting. */
function readTheme(): Theme {
  if (typeof document === 'undefined') return 'light';
  const preference = document.documentElement.getAttribute('data-theme');
  if (preference === 'dark') return 'dark';
  if (preference === 'light') return 'light';
  return typeof matchMedia === 'function' && matchMedia('(prefers-color-scheme: dark)').matches
    ? 'dark'
    : 'light';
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

/** The resolved theme (`light` or `dark`), reactive: it follows the account menu and the system. */
export function useResolvedTheme(): Theme {
  return useSyncExternalStore(subscribe, readTheme, () => 'light');
}
