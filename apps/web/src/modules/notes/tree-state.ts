import { useQueryClient, type QueryClient } from '@tanstack/react-query';
import { useSyncExternalStore } from 'react';

/*
 * What the tree remembers while you move between Notes screens: which rows are open and which
 * row is active. Every screen renders its own layout, so a tree that kept this in component
 * state would close itself on each navigation. The store belongs to the app's query client;
 * `tree-memory.ts` keeps the open rows in this browser.
 */

export interface TreeUi {
  expansion: ReadonlyMap<string, boolean>;
  activeId: string | null;
  /** A page just created by this tab: its screen selects the title once. */
  newPageKey: string | null;
  /** A page whose Share dialog opens with it, once: "Through …" in the dialog of a page under it. */
  shareKey: string | null;
  /** The page's side panel, kept while you move between pages in this tab; closed by default. */
  panel: PagePanel | null;
  /**
   * When this tab opened each page (ms). The server records a page again only after five minutes,
   * so Recents puts the one just reopened first by this (`opened.ts`).
   */
  opened: ReadonlyMap<string, number>;
}

export type PagePanel = 'edits';

export interface TreeUiStore {
  subscribe: (listener: () => void) => () => void;
  getSnapshot: () => TreeUi;
  update: (change: (previous: TreeUi) => TreeUi) => void;
}

function createTreeUiStore(): TreeUiStore {
  let value: TreeUi = {
    expansion: new Map(),
    activeId: null,
    newPageKey: null,
    shareKey: null,
    panel: null,
    opened: new Map(),
  };
  const listeners = new Set<() => void>();
  return {
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    getSnapshot: () => value,
    update(change) {
      value = change(value);
      for (const listener of [...listeners]) listener();
    },
  };
}

/** The rows with `ids` open or closed, as the newest changes (the memory keeps the newest). */
export function withRows(
  expansion: ReadonlyMap<string, boolean>,
  ids: readonly string[],
  open: boolean,
): Map<string, boolean> {
  const next = new Map(expansion);
  for (const id of ids) {
    next.delete(id);
    next.set(id, open);
  }
  return next;
}

const stores = new WeakMap<QueryClient, TreeUiStore>();

/** The store of a query client; tests use it to set what is expanded before a screen opens. */
export function treeUiStoreFor(client: QueryClient): TreeUiStore {
  return storeFor(client);
}

function storeFor(client: QueryClient): TreeUiStore {
  let store = stores.get(client);
  if (!store) {
    store = createTreeUiStore();
    stores.set(client, store);
  }
  return store;
}

export function useTreeUi(): {
  ui: TreeUi;
  update: (change: (previous: TreeUi) => TreeUi) => void;
} {
  const store = storeFor(useQueryClient());
  const ui = useSyncExternalStore(store.subscribe, store.getSnapshot);
  return { ui, update: store.update };
}
