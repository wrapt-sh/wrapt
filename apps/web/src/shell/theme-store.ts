import {
  THEME_STORAGE_KEY,
  applyThemePreference,
  readThemePreference,
  type ThemePreference,
} from '@wrapt/ui';
import { useSyncExternalStore } from 'react';

const listeners = new Set<() => void>();

/** Another tab changed the stored preference: apply it to this page once, then tell the readers. */
function onStorage(event: StorageEvent): void {
  if (event.key !== THEME_STORAGE_KEY && event.key !== null) return;
  applyThemePreference(readThemePreference(), { persist: false });
  for (const listener of [...listeners]) listener();
}

/** One `storage` listener for all readers: attached with the first, removed with the last. */
function subscribe(listener: () => void): () => void {
  if (listeners.size === 0) window.addEventListener('storage', onStorage);
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) window.removeEventListener('storage', onStorage);
  };
}

/**
 * Applies, stores and announces a theme preference. The account menu and the palette both go
 * through here, so whichever changed it, the other one shows the same thing.
 */
export function setThemePreference(preference: ThemePreference): void {
  applyThemePreference(preference);
  for (const listener of [...listeners]) listener();
}

/** The stored preference, reactive. */
export function useThemePreference(): ThemePreference {
  return useSyncExternalStore(subscribe, readThemePreference, () => 'system');
}
