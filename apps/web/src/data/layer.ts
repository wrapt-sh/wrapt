/**
 * The data layer: the app singletons that the query factories, the optimistic hook, persistence
 * and the realtime wiring share, created once per `QueryClient`.
 *
 * ```ts
 * const layer = createDataLayer(queryClient, { registry, viewer, coverage, persist });
 * setDataLayer(layer);                       // the SDK functions read it (`current.ts`)
 * ```
 *
 * Boot and the realtime wiring (plan 4.5) use `layer.ledger`, `layer.generation`,
 * `layer.readEpochs` and `layer.persistence`; modules only ever call the SDK functions.
 */
import type { QueryClient } from '@tanstack/react-query';
import type { Viewer } from '@/shell/gating';
import type { ModuleRegistry } from '@/shell/registry';
import { noCoverage, type Coverage } from './coverage';
import { createPersistence, type Persistence, type PersistenceConfig } from './persistence';
import { createQueryFactories, type QueryFactories, type ReadContext } from './queries';
import {
  createGeneration,
  createReadEpochs,
  createWriteLedger,
  type Generation,
  type ReadEpochs,
  type WriteLedger,
} from './write-ledger';

export interface DataLayerDeps {
  /** The registry `entityQuery(ref)` resolves prefixes through. */
  registry: ModuleRegistry;
  /** Who is looking now (gated modules resolve to `undefined`). */
  viewer: () => Viewer;
  /** The realtime client's coverage; absent means no realtime. */
  coverage?: Coverage;
  /** Persistence settings; absent means nothing is persisted. */
  persist?: Omit<PersistenceConfig, 'generation'>;
  now?: () => number;
  schedule?: (fn: () => void) => void;
}

export interface DataLayer {
  queryClient: QueryClient;
  registry: ModuleRegistry;
  viewer: () => Viewer;
  generation: Generation;
  ledger: WriteLedger;
  readEpochs: ReadEpochs;
  coverage: Coverage;
  persistence: Persistence | undefined;
  /** What the shared `queryFn` reads (the factories read it when a query runs). */
  readContext: ReadContext;
  queries: QueryFactories;
  /** Access changes clear auxiliary data that has no realtime topic (ID2 D10). */
  onAccessChange: (listener: () => void) => () => void;
  accessChanged: () => void;
  /** Stops the layer's cache listeners. */
  dispose: () => void;
}

/** Idle time after a query is removed before unreferenced ledger entries are dropped. */
const GC_DELAY_MS = 1000;

export function createDataLayer(queryClient: QueryClient, deps: DataLayerDeps): DataLayer {
  const accessListeners = new Set<() => void>();
  const accessChanged = (): void => {
    for (const listener of accessListeners) listener();
  };
  const source = createGeneration();
  const generation: Generation = {
    current: source.current,
    advance: () => {
      const next = source.advance();
      accessChanged();
      return next;
    },
  };
  const ledger = createWriteLedger(queryClient, {
    generation,
    ...(deps.now ? { now: deps.now } : {}),
  });
  const readEpochs = createReadEpochs(queryClient);
  const coverage = deps.coverage ?? noCoverage;
  const persistence = deps.persist ? createPersistence({ ...deps.persist, generation }) : undefined;
  const stopTracking = persistence?.trackEligibility(queryClient);

  let gcTimer: ReturnType<typeof setTimeout> | undefined;
  const offGc = queryClient.getQueryCache().subscribe((event) => {
    if (event.type !== 'removed' || gcTimer !== undefined) return;
    gcTimer = setTimeout(() => {
      gcTimer = undefined;
      ledger.gc();
    }, GC_DELAY_MS);
  });

  const readContext: ReadContext = {
    queryClient,
    ledger,
    generation,
    readEpochs,
    coverage,
    persistence,
    ...(deps.schedule ? { schedule: deps.schedule } : {}),
  };
  const queries = createQueryFactories(() => readContext);

  return {
    queryClient,
    registry: deps.registry,
    viewer: deps.viewer,
    generation,
    ledger,
    readEpochs,
    coverage,
    persistence,
    readContext,
    queries,
    onAccessChange: (listener) => {
      accessListeners.add(listener);
      return () => {
        accessListeners.delete(listener);
      };
    },
    accessChanged,
    dispose: () => {
      accessListeners.clear();
      offGc();
      if (gcTimer !== undefined) clearTimeout(gcTimer);
      stopTracking?.();
      readEpochs.dispose();
    },
  };
}
