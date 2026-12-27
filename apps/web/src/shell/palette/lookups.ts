/**
 * The palette's asynchronous providers behind one small store (plan 4.8): the exact-ref lookup,
 * the recent refs' re-resolution and the entity search. Each runs through the generation-checked
 * runner of `async.ts`, so a slow answer for an earlier query is never applied. Plain TypeScript
 * with a subscribe/snapshot pair, so React reads it with `useSyncExternalStore` and the logic is
 * testable without a DOM.
 */
import type { RefResolver } from '../refs/types';
import type { SearchProvider, SearchResponse } from '../search/types';
import { createAsyncRunner } from './async';
import { parseQuery } from './model';
import { ENTITY_DEBOUNCE_MS, ENTITY_MIN_CHARS, searchEntities } from './providers/entities';
import { exactRefOf, resolveExactRow } from './providers/exact-ref';
import { loadRecentRows, type RecentSource } from './providers/recent';
import type { PaletteItem } from './types';

export interface LookupsSnapshot {
  /** The canonical ref the query is, if it is one (the row is pending until `exact` has it). */
  exactRef: string | null;
  /** The lookup for `exactRef` failed (settled; `retryExact` or the same ref again retries). */
  exactFailed: boolean;
  /** The resolved row for `exactRef`; ignore it when its `ref` differs. */
  exact: PaletteItem | null;
  /** The entity search answer for the latest settled query; kept while a newer one is searched. */
  entities: SearchResponse | null;
  /** An entity search is pending (debounce or request). */
  searching: boolean;
  /** Recent refs, re-resolved. */
  recent: readonly PaletteItem[];
  /** The entity search failed (the palette stays usable with its local results). */
  searchFailed: boolean;
}

export interface Lookups {
  subscribe: (listener: () => void) => () => void;
  getSnapshot: () => LookupsSnapshot;
  /** The query changed (or the palette just opened with one). `inPage`: a sub-page is open. */
  setQuery: (query: string, inPage: boolean) => void;
  /** Looks the current exact ref up again (after a failure). */
  retryExact: () => void;
  /** Re-resolves the recent refs (once per open). */
  loadRecent: () => void;
  /**
   * Sets what the next entity search is limited to: the viewer's kinds and the project scope.
   * Read when a search starts, so the palette calls it from an effect, not while rendering.
   */
  configure: (options: { kinds?: readonly string[]; project?: string | undefined }) => void;
  /** Allows work and notifications (again, after `stop`; React strict mode runs effects twice). */
  start: () => void;
  /** Cancels everything in flight and ignores later answers until `start`. */
  stop: () => void;
}

export interface LookupsDeps {
  refs: RefResolver;
  search: SearchProvider;
  /** The person's recent refs (the server's visits, home-launchpad E8). */
  recent: RecentSource;
  /** The entity kinds of the modules the viewer can see; the search is limited to them. */
  kinds?: () => readonly string[];
  /** The project scope of the entity search (`<slug>` or `all`); absent while projects are off. */
  project?: () => string | undefined;
}

export function createLookups(deps: LookupsDeps): Lookups {
  let snapshot: LookupsSnapshot = {
    exactRef: null,
    exact: null,
    exactFailed: false,
    entities: null,
    searching: false,
    recent: [],
    searchFailed: false,
  };
  const listeners = new Set<() => void>();
  const exactRunner = createAsyncRunner();
  const entityRunner = createAsyncRunner({ debounceMs: ENTITY_DEBOUNCE_MS });
  const recentRunner = createAsyncRunner();
  let disposed = false;
  let kinds: readonly string[] | undefined;
  let project: string | undefined;

  const update = (patch: Partial<LookupsSnapshot>) => {
    if (disposed) return;
    snapshot = { ...snapshot, ...patch };
    for (const listener of [...listeners]) listener();
  };

  const lookUpExact = (ref: string) => {
    update({ exactRef: ref, exact: null, exactFailed: false });
    exactRunner.run(
      (signal) => resolveExactRow(deps.refs, ref, signal),
      (row) => {
        update({ exact: row, exactFailed: false });
      },
      () => {
        update({ exactFailed: true });
      },
    );
  };

  return {
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    getSnapshot: () => snapshot,
    setQuery: (query, inPage) => {
      const { mode, text } = parseQuery(query);

      const ref = inPage || mode === 'commands' ? null : exactRefOf(text);
      if (ref !== snapshot.exactRef) {
        if (ref === null) {
          exactRunner.cancel();
          update({ exactRef: null, exact: null, exactFailed: false });
        } else {
          lookUpExact(ref);
        }
      } else if (ref !== null && snapshot.exactFailed) {
        lookUpExact(ref);
      }

      const wanted = !inPage && mode === 'all' && text.trim().length >= ENTITY_MIN_CHARS;
      if (!wanted) {
        entityRunner.cancel();
        update({ entities: null, searching: false, searchFailed: false });
        return;
      }
      update({ searching: true });
      entityRunner.run(
        (signal) =>
          searchEntities(
            deps.search,
            text,
            signal,
            kinds ?? deps.kinds?.(),
            project ?? deps.project?.(),
          ),
        (entities) => {
          update({ entities, searching: false, searchFailed: false });
        },
        () => {
          // The previous query's rows would answer another question: drop them (plan D5).
          update({ entities: null, searching: false, searchFailed: true });
        },
      );
    },
    configure: (options) => {
      kinds = options.kinds;
      project = options.project;
    },
    retryExact: () => {
      if (snapshot.exactRef !== null && snapshot.exactFailed) lookUpExact(snapshot.exactRef);
    },
    loadRecent: () => {
      recentRunner.run(
        (signal) =>
          loadRecentRows(deps.recent, deps.refs, signal, (recent) => {
            update({ recent });
          }),
        (recent) => {
          update({ recent });
        },
      );
    },
    start: () => {
      disposed = false;
      // `stop` cancelled an exact lookup that had not answered: ask again, or the row stays
      // pending (the next `setQuery` with the same ref would see it as already in flight).
      const { exactRef, exact, exactFailed } = snapshot;
      if (exactRef !== null && exact === null && !exactFailed) lookUpExact(exactRef);
    },
    stop: () => {
      disposed = true;
      exactRunner.cancel();
      entityRunner.cancel();
      recentRunner.cancel();
    },
  };
}
