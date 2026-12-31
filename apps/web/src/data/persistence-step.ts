/**
 * The persistence boot step (plan 4.3 extension point E2a, D10, D12b).
 *
 * It creates the app's data layer (`createDataLayer`, installed with `setDataLayer`) over the
 * IndexedDB store, restores the persisted query cache, and starts saving. Order matters and is
 * guaranteed by the sequence, not by React:
 *
 * 1. the step awaits `persistQueryClientRestore` here, in boot, before the realtime step runs;
 * 2. the realtime step then reads the restored queries (and the `feed_seq` saved with them), so
 *    its first `hello` can subscribe their topics and resume from that `feed_seq`;
 * 3. only afterwards does boot render, so a provider that restores on mount (the
 *    `PersistQueryClientProvider` effect) would restore a second time, too late to matter. The
 *    step therefore returns a plain `QueryClientProvider` (`providesQueryClient`) and starts
 *    `startSaving` itself, outside React (writes coalesced to one per second, snapshot at write time).
 *
 * Persistence is best effort: a store that throws (private mode, quota) is treated as empty and
 * as write-only-failing, never as a boot failure.
 */
import type { Bootstrap } from '@wrapt/api-client/platform';
import { QueryClientProvider } from '@tanstack/react-query';
import { persistQueryClientRestore } from '@tanstack/react-query-persist-client';
import { createElement } from 'react';
import type { BootStep } from '@/boot/boot';
import { release as appRelease } from '@/release';
import { createModuleRegistry } from '@/shell/registry';
import type { ModuleManifest } from '@/shell/sdk/manifest';
import { pluginsKey } from '@/shell/plugin-host/installed';
import { pageManifests } from '@/shell/services';
import type { Viewer } from '@/shell/gating';
import { setDataLayer } from './current';
import { createDataLayer } from './layer';
import { createLateCoverage } from './late-coverage';
import { createIdbStore, type KeyValueStore } from './persistence';
import { registerClearHook } from './session';

export interface PersistenceStepOptions {
  /** Defaults to IndexedDB (`wrapt` / `query-cache`). */
  store?: KeyValueStore;
  /**
   * The manifests the data layer resolves refs and `persist` through. Defaults to the app's
   * modules the bootstrap enables; when given they are used as they are (tests, journeys).
   */
  modules?: readonly ModuleManifest[];
  /** Defaults to this page's release (half of the cache `buster`). */
  release?: string;
}

/** A store that never throws: reads fail as empty, writes are dropped. */
function bestEffort(store: KeyValueStore): KeyValueStore {
  return {
    get: async (key) => {
      try {
        return await store.get(key);
      } catch {
        return undefined;
      }
    },
    set: async (key, value) => {
      try {
        await store.set(key, value);
      } catch {
        // Quota or a blocked database: the cache is an optimization.
      }
    },
    del: async (key) => {
      try {
        await store.del(key);
      } catch {
        // Nothing to remove.
      }
    },
  };
}

/**
 * The authorization context a snapshot is saved under: user id, role, sorted data classes, sorted
 * features, sorted enabled modules, and the loaded plugins with their versions, because another
 * version may read what the server answers in another way. A restore under a different context
 * discards the snapshot.
 */
export function authorizationContext(
  bootstrap: Pick<Bootstrap, 'user' | 'role' | 'data_classes' | 'features' | 'modules'>,
): string {
  const sorted = (values: readonly string[]): string[] => [...values].sort();
  return JSON.stringify([
    bootstrap.user.id,
    bootstrap.role,
    sorted(bootstrap.data_classes),
    sorted(bootstrap.features),
    sorted(bootstrap.modules),
    pluginsKey(bootstrap),
  ]);
}

export function createPersistenceStep(options: PersistenceStepOptions = {}): BootStep {
  return async ({ bootstrap, queryClient, plugins }) => {
    const manifests = options.modules ?? pageManifests(bootstrap, plugins);
    const registry = createModuleRegistry(manifests);
    const viewer = (): Viewer => ({ role: bootstrap.role, features: bootstrap.features });
    const layer = createDataLayer(queryClient, {
      registry,
      viewer,
      coverage: createLateCoverage(),
      persist: {
        store: bestEffort(options.store ?? createIdbStore()),
        release: options.release ?? appRelease,
        userId: bootstrap.user.id,
        context: authorizationContext(bootstrap),
        persistKeys: () => registry.visibleModules(viewer()).flatMap((m) => m.persist ?? []),
        isGuest: () => bootstrap.role === 'guest',
      },
    });
    setDataLayer(layer);
    const persistence = layer.persistence;
    if (!persistence) throw new Error('The data layer was created without persistence');

    try {
      await persistQueryClientRestore({ queryClient, ...persistence.persistOptions });
    } catch {
      // A corrupt or unreadable cache was removed by the restore; start empty.
    }

    let unsubscribe: (() => void) | undefined = persistence.startSaving(queryClient);
    const stopSaving = (): void => {
      unsubscribe?.();
      unsubscribe = undefined;
    };
    // Sign-out, 401, user change: stop saving first (a late save would write an empty record),
    // then empty the store.
    const unregister = registerClearHook(async () => {
      stopSaving();
      await persistence.clearAll();
    });

    return {
      providesQueryClient: true,
      wrap: (children) => createElement(QueryClientProvider, { client: queryClient }, children),
      dispose: () => {
        stopSaving();
        unregister();
        layer.dispose();
        setDataLayer(undefined);
      },
    };
  };
}
