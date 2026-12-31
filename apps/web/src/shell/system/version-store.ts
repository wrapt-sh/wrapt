import type { AnyRouter } from '@tanstack/react-router';
import { createStore, useStore, type StoreApi } from 'zustand';
import { release as clientRelease } from '@/release';
import { isOutdated } from './version';

/**
 * `current`: nothing to do. `available`: a newer build exists (the server's version changed or a
 * chunk did not load) or a plugin was added; the next navigation is a full page load. `required`: this client is older
 * than the server's `min_client_version` and must reload (plan D8).
 */
export type VersionSkewState = 'current' | 'available' | 'required';

export interface ReleaseInfo {
  version?: string | undefined;
  min_client_version?: string | undefined;
}

export interface VersionState {
  state: VersionSkewState;
  /** The server version the page booted against; later releases are compared with it. */
  bootServerVersion: string | undefined;
  /** Bootstrap's release data. */
  setBootRelease: (info: ReleaseInfo) => void;
  /** A `welcome` or `system` frame's release data. */
  onServerRelease: (info: { server_version?: string; min_client_version?: string }) => void;
  /** A lazy chunk did not load: the deployed build moved on. */
  chunkFailed: () => void;
  /** A plugin was added after this page was opened: its screens come with a full page load. */
  pluginAdded: () => void;
}

export type VersionStore = StoreApi<VersionState>;

/** `required` is final for the page; `available` never replaces it. */
function escalate(current: VersionSkewState, next: VersionSkewState): VersionSkewState {
  return current === 'required' ? current : next;
}

export function createVersionStore(client: string = clientRelease): VersionStore {
  return createStore<VersionState>()((set, get) => ({
    state: 'current',
    bootServerVersion: undefined,
    setBootRelease: ({ version, min_client_version }) => {
      set((s) => ({
        bootServerVersion: version ?? s.bootServerVersion,
        state: isOutdated(client, min_client_version) ? 'required' : s.state,
      }));
    },
    onServerRelease: ({ server_version, min_client_version }) => {
      const { bootServerVersion, state } = get();
      if (isOutdated(client, min_client_version)) {
        set({ state: 'required' });
        return;
      }
      if (server_version === undefined) return;
      if (bootServerVersion === undefined) {
        set({ bootServerVersion: server_version });
      } else if (server_version !== bootServerVersion) {
        set({ state: escalate(state, 'available') });
      }
    },
    chunkFailed: () => {
      set((s) => ({ state: escalate(s.state, 'available') }));
    },
    pluginAdded: () => {
      set((s) => ({ state: escalate(s.state, 'available') }));
    },
  }));
}

/** The app's version store. */
export const versionStore: VersionStore = createVersionStore();

export function useVersionState(store: VersionStore = versionStore): VersionSkewState {
  return useStore(store, (s) => s.state);
}

/**
 * A failed dynamic import (Vite's `vite:preloadError`) means the deployed assets changed. Marks
 * `available` and does not reload at once: the next navigation does (see `installSkewNavigation`).
 * Returns the remover.
 */
export function installPreloadErrorHandler(
  store: VersionStore = versionStore,
  target: Pick<Window, 'addEventListener' | 'removeEventListener'> = window,
): () => void {
  const handler = () => {
    store.getState().chunkFailed();
  };
  target.addEventListener('vite:preloadError', handler);
  return () => {
    target.removeEventListener('vite:preloadError', handler);
  };
}

/**
 * While the state is `available`, the next navigation that changes the URL becomes a full page
 * load (`location.assign`), which fetches the new build. Returns the unsubscribe.
 */
export function installSkewNavigation(
  router: Pick<AnyRouter, 'subscribe'>,
  store: VersionStore,
  location: Pick<Location, 'assign'>,
): () => void {
  return router.subscribe('onBeforeNavigate', (event) => {
    if (!event.hrefChanged) return;
    if (store.getState().state === 'current') return;
    location.assign(event.toLocation.href);
  });
}

/** Whether an error thrown by a lazy import is a chunk that did not load (any browser's wording). */
export function isChunkLoadError(error: unknown): boolean {
  if (!(error instanceof Error)) return false;
  if (error.name === 'ChunkLoadError') return true;
  return (
    error instanceof TypeError &&
    /failed to fetch dynamically imported module|importing a module script failed|error loading dynamically imported module/i.test(
      error.message,
    )
  );
}
