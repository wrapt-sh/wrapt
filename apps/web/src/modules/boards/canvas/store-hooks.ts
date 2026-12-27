import { useSyncExternalStore } from 'react';
import type { BoardStore } from '@wrapt/board-engine';

/** What changed: any notification, the items, the selection or the viewport. */
export type StoreSlice = 'any' | 'doc' | 'selection' | 'viewport';

interface Handle {
  subscribe: (listener: () => void) => () => void;
  get: (slice: StoreSlice) => number;
}

const handles = new WeakMap<BoardStore, Handle>();

/**
 * One counter per slice of a store, bumped on each notification in which that slice changed. The
 * engine store notifies for everything (document, selection, viewport, undo stack); the slices
 * let a component render for what it shows: the item layer must not render at every pan frame.
 * The document slice follows the store's `revision` (one count per document transaction, no
 * read of the items); `selection` and `viewport` are cached by the store, so a changed identity is
 * a change.
 */
function handleOf(store: BoardStore): Handle {
  const existing = handles.get(store);
  if (existing) return existing;
  const counters: Record<StoreSlice, number> = { any: 0, doc: 0, selection: 0, viewport: 0 };
  const listeners = new Set<() => void>();
  let off: (() => void) | undefined;
  let lastRevision = store.revision;
  let lastSelection = store.selection;
  let lastViewport = store.viewport;
  const onChange = (): void => {
    counters.any += 1;
    if (store.revision !== lastRevision) {
      lastRevision = store.revision;
      counters.doc += 1;
    }
    if (store.selection !== lastSelection) {
      lastSelection = store.selection;
      counters.selection += 1;
    }
    if (store.viewport !== lastViewport) {
      lastViewport = store.viewport;
      counters.viewport += 1;
    }
    for (const listener of Array.from(listeners)) listener();
  };
  const handle: Handle = {
    subscribe(listener) {
      listeners.add(listener);
      if (off === undefined) {
        // Changes made while nobody listened still show: catch up with one bump of each slice.
        counters.any += 1;
        counters.doc += 1;
        counters.selection += 1;
        counters.viewport += 1;
        lastRevision = store.revision;
        lastSelection = store.selection;
        lastViewport = store.viewport;
        off = store.subscribe(onChange);
      }
      return () => {
        listeners.delete(listener);
        if (listeners.size === 0 && off !== undefined) {
          off();
          off = undefined;
        }
      };
    },
    get: (slice) => counters[slice],
  };
  handles.set(store, handle);
  return handle;
}

const NONE: Handle = { subscribe: () => () => undefined, get: () => 0 };

/** Re-renders the component when `slice` of the store changes; returns a counter to depend on. */
export function useStoreChange(store: BoardStore | null, slice: StoreSlice = 'any'): number {
  const handle = store === null ? NONE : handleOf(store);
  return useSyncExternalStore(
    handle.subscribe,
    () => handle.get(slice),
    () => 0,
  );
}
