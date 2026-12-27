import type { WraptYProvider, ProviderState } from '@wrapt/editor/provider';
import { useCallback, useSyncExternalStore } from 'react';

/*
 * The provider's state for React. This file imports types only: `@wrapt/editor/provider` stays
 * in the lazy `NoteBody` chunk (WK2b D14).
 */

const snapshots = new WeakMap<WraptYProvider, { key: string; value: ProviderState }>();

function read(provider: WraptYProvider): ProviderState {
  const value: ProviderState = {
    saveState: provider.saveState,
    unpersisted: provider.unpersisted,
    rejected: provider.rejected,
    access: provider.access === null ? null : { ...provider.access },
    warning: provider.warning,
    closed: provider.closed,
  };
  const key = JSON.stringify(value);
  const cached = snapshots.get(provider);
  if (cached?.key === key) return cached.value;
  snapshots.set(provider, { key, value });
  return value;
}

/** The provider's save state, access, warning and close reason; `null` before a page is open. */
export function useProviderState(provider: WraptYProvider | null): ProviderState | null {
  const subscribe = useCallback(
    (listener: () => void) => (provider ? provider.subscribeExtra(listener) : () => undefined),
    [provider],
  );
  const getSnapshot = useCallback(() => (provider ? read(provider) : null), [provider]);
  return useSyncExternalStore(subscribe, getSnapshot);
}

/** Whether the server's state has been applied to the document (it never returns to false). */
export function useProviderSynced(provider: WraptYProvider | null): boolean {
  const subscribe = useCallback(
    (listener: () => void) => (provider ? provider.subscribe(listener) : () => undefined),
    [provider],
  );
  const getSnapshot = useCallback(() => provider?.synced === true, [provider]);
  return useSyncExternalStore(subscribe, getSnapshot);
}
