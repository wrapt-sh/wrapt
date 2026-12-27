import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  type AnyRouter,
} from '@tanstack/react-router';
import { describe, expect, it, vi } from 'vitest';
import { createMaintenanceStore } from './maintenance-store';
import {
  createVersionStore,
  installPreloadErrorHandler,
  installSkewNavigation,
  isChunkLoadError,
} from './version-store';

describe('version store', () => {
  it('starts current; a dev client is never blocked', () => {
    const store = createVersionStore('dev');
    store.getState().setBootRelease({ version: '2026.10.23', min_client_version: '2026.10.20' });
    expect(store.getState().state).toBe('current');
    expect(store.getState().bootServerVersion).toBe('2026.10.23');
  });

  it('blocks when the client is older than the bootstrap minimum', () => {
    const store = createVersionStore('2026.10.01');
    store.getState().setBootRelease({ version: '2026.10.23', min_client_version: '2026.10.20' });
    expect(store.getState().state).toBe('required');
  });

  it('blocks on a later frame that raises the minimum, and required stays', () => {
    const store = createVersionStore('2026.10.23');
    store.getState().setBootRelease({ version: '2026.10.23', min_client_version: '2026.10.20' });
    store
      .getState()
      .onServerRelease({ server_version: '2026.10.24', min_client_version: '2026.10.24' });
    expect(store.getState().state).toBe('required');
    store.getState().chunkFailed();
    store
      .getState()
      .onServerRelease({ server_version: '2026.10.25', min_client_version: '2026.10.20' });
    expect(store.getState().state).toBe('required');
  });

  it('shows available when the server version differs from the boot one, not when it is equal', () => {
    const store = createVersionStore('2026.10.23');
    store.getState().setBootRelease({ version: '2026.10.23', min_client_version: '2026.10.20' });
    store
      .getState()
      .onServerRelease({ server_version: '2026.10.23', min_client_version: '2026.10.20' });
    expect(store.getState().state).toBe('current');
    store
      .getState()
      .onServerRelease({ server_version: '2026.10.24', min_client_version: '2026.10.20' });
    expect(store.getState().state).toBe('available');
  });

  it('adopts the first server version as the boot one when bootstrap gave none', () => {
    const store = createVersionStore('2026.10.23');
    store.getState().onServerRelease({ server_version: '2026.10.23' });
    expect(store.getState().state).toBe('current');
    expect(store.getState().bootServerVersion).toBe('2026.10.23');
  });

  it('an unparseable minimum never blocks', () => {
    const store = createVersionStore('2026.10.23');
    store.getState().onServerRelease({ server_version: 'a1b2c3d', min_client_version: 'a1b2c3d' });
    expect(store.getState().state).not.toBe('required');
  });

  it('chunkFailed marks available', () => {
    const store = createVersionStore('dev');
    store.getState().chunkFailed();
    expect(store.getState().state).toBe('available');
  });
});

describe('installPreloadErrorHandler', () => {
  it('marks available on vite:preloadError without reloading, and can be removed', () => {
    const store = createVersionStore('dev');
    const remove = installPreloadErrorHandler(store, window);
    window.dispatchEvent(new Event('vite:preloadError'));
    expect(store.getState().state).toBe('available');
    remove();
    const second = createVersionStore('dev');
    const removeSecond = installPreloadErrorHandler(second, window);
    removeSecond();
    window.dispatchEvent(new Event('vite:preloadError'));
    expect(second.getState().state).toBe('current');
  });
});

describe('installSkewNavigation', () => {
  function makeRouter(): AnyRouter {
    const root = createRootRoute();
    const routes = ['/', '/a', '/b'].map((path) =>
      createRoute({ getParentRoute: () => root, path }),
    );
    return createRouter({
      routeTree: root.addChildren(routes),
      history: createMemoryHistory({ initialEntries: ['/'] }),
    });
  }

  it('turns the next navigation into a full load when available', async () => {
    const router = makeRouter();
    const store = createVersionStore('dev');
    const assign = vi.fn();
    installSkewNavigation(router, store, { assign });
    await router.navigate({ href: '/a' });
    expect(assign).not.toHaveBeenCalled();
    store.getState().chunkFailed();
    await router.navigate({ href: '/b' });
    expect(assign).toHaveBeenCalledWith('/b');
  });

  it('stops after the unsubscribe', async () => {
    const router = makeRouter();
    const store = createVersionStore('dev');
    store.getState().chunkFailed();
    const assign = vi.fn();
    const stop = installSkewNavigation(router, store, { assign });
    stop();
    await router.navigate({ href: '/a' });
    expect(assign).not.toHaveBeenCalled();
  });
});

describe('isChunkLoadError', () => {
  it('recognises the browsers wordings and ChunkLoadError', () => {
    expect(
      isChunkLoadError(
        new TypeError('Failed to fetch dynamically imported module: https://x.example/a.js'),
      ),
    ).toBe(true);
    expect(isChunkLoadError(new TypeError('Importing a module script failed.'))).toBe(true);
    const named = new Error('x');
    named.name = 'ChunkLoadError';
    expect(isChunkLoadError(named)).toBe(true);
    expect(isChunkLoadError(new Error('chunk 404'))).toBe(false);
    expect(isChunkLoadError('Failed to fetch dynamically imported module')).toBe(false);
  });
});

describe('maintenance store', () => {
  it('sets and clears read-only with its message', () => {
    const store = createMaintenanceStore();
    store.getState().setMaintenance({ read_only: true, message: 'Database upgrade' });
    expect(store.getState()).toMatchObject({ readOnly: true, message: 'Database upgrade' });
    store.getState().setMaintenance({ read_only: false });
    expect(store.getState()).toMatchObject({ readOnly: false, message: undefined });
  });
});
