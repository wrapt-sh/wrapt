import { registerClearHook } from '@/shell/sdk';

/*
 * The offline store's name and its sign-out cleanup, kept tiny and dependency-free so the manifest
 * (the entry chunk) can import it: the cleanup must be registered from the first page load, even
 * when no board is opened in this tab, because the database outlives the page (BD7b C4).
 */

export const OFFLINE_DB = 'workplace-boards-offline';

/** Stores that are open in this tab; each deletes its data and closes to writes when asked. */
const live = new Set<() => Promise<void>>();

/** Registers an open store's `deleteAll`; returns the function that forgets it. */
export function trackOfflineStore(wipe: () => Promise<void>): () => void {
  live.add(wipe);
  return () => {
    live.delete(wipe);
  };
}

/**
 * Deletes the whole database: every open store in this tab first closes to writes and its
 * connection, then the database is deleted by name (it may hold boards of a previous page load).
 * Best effort, never throws.
 */
export async function wipeOfflineDatabase(): Promise<void> {
  await Promise.allSettled([...live].map((wipe) => wipe()));
  if (typeof indexedDB === 'undefined') return;
  await new Promise<void>((resolve) => {
    try {
      const request = indexedDB.deleteDatabase(OFFLINE_DB);
      request.onsuccess = () => {
        resolve();
      };
      request.onerror = () => {
        resolve();
      };
      // Another tab holds a connection open: it closes on `versionchange`; do not wait forever.
      request.onblocked = () => {
        setTimeout(resolve, 2000);
      };
    } catch {
      resolve();
    }
  });
}

registerClearHook(wipeOfflineDatabase);
