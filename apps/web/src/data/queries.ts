/**
 * Query option factories (ADR-0021 §1, plan 4.4, D10, D19, D25, D26).
 *
 * Every query of the app is built here, so every read goes through one `queryFn` that
 *
 * 1. waits (observed queries only, at most 500 ms) for the query's realtime topics to be covered;
 * 2. records the read epoch, the authorization generation and whether the read is covered, then
 *    sends the GET;
 * 3. sends it again when the epoch or the generation advanced meanwhile (at most twice; then an
 *    advanced epoch invalidates the query once more after it settles, and an advanced generation
 *    fails the query);
 * 4. `unwrap`s the result, offers the entity (or each list row) to the write ledger as a server
 *    snapshot and returns the derived value;
 * 5. reports to persistence whether it returned the payload exactly as received from an eligible
 *    GET.
 *
 * This is the only file in `src/` exempt from the inline-`queryKey` lint rule (D5), though it
 * builds keys with the key helpers anyway. `bound-queries.ts` binds these factories to the app's
 * data layer for modules and the shell.
 */
import {
  ApiError,
  auxKey,
  entityKey,
  isNoStore,
  listKey,
  listRows,
  parseQueryKey,
  replaceRow,
  rowRef,
  unwrap,
  type FetchResultLike,
} from '@wrapt/api-client/query';
import {
  hashKey,
  type QueryClient,
  type QueryFunctionContext,
  type QueryKey,
} from '@tanstack/react-query';
import type { QueryScope } from '@/shell/sdk/manifest';
import type { Coverage } from './coverage';
import {
  isEntityRow,
  sameContent,
  type Generation,
  type ReadEpochs,
  type WriteLedger,
} from './write-ledger';

/** The options a factory returns: a key and the shared `queryFn`; spread into any TanStack call. */
export interface QueryOptionsOf<K extends QueryKey, T> {
  queryKey: K;
  queryFn: (context: QueryFunctionContext<K>) => Promise<T>;
}

/** A page read uses the list's key and the cursor TanStack passes for that page. */
export interface InfiniteListQueryOptionsOf<TPage, TParam> {
  queryKey: readonly unknown[];
  queryFn: (context: QueryFunctionContext & { pageParam: TParam }) => Promise<TPage>;
  initialPageParam: TParam;
  getNextPageParam: (lastPage: TPage) => TParam | undefined | null;
}

/** The GET of a query. Pass `signal` to the request. */
export type Fetcher<T> = (signal: AbortSignal) => Promise<FetchResultLike<T>>;

/** What a factory `queryFn` tells persistence about the payload it returned (plan D10). */
export interface ReadReport {
  /** A covered read, without `no-store`, returned exactly as received, not raced. */
  eligible: boolean;
  /** The generation the read was sent in. */
  generation: number;
  /** False once the ledger changed the refs of the payload after the read. */
  stillValid: () => boolean;
}

/** Implemented by persistence; absent when the app persists nothing (tests, guests' boot). */
export interface ReadReporter {
  reportRead: (queryHash: string, report: ReadReport) => void;
  clearRead: (queryHash: string) => void;
}

/** The app singletons the shared `queryFn` needs. */
export interface ReadContext {
  queryClient: QueryClient;
  ledger: WriteLedger;
  generation: Generation;
  readEpochs: ReadEpochs;
  coverage: Coverage;
  persistence?: ReadReporter | undefined;
  /** Runs `fn` on the next macrotask; overridable for tests. */
  schedule?: (fn: () => void) => void;
}

const defaultSchedule = (fn: () => void): void => void setTimeout(fn, 0);

/** A read is sent again at most twice when an invalidation or quarantine happened meanwhile. */
export const MAX_RESENDS = 2;
/** How long an observed read waits for its topics to be covered (plan D26). */
export const COVERAGE_WAIT_MS = 500;

interface Sent<T> {
  result: FetchResultLike<T>;
  generation: number;
  covered: boolean;
  /** The epoch still moved after the last allowed re-send. */
  raced: boolean;
}

/**
 * The factories over a context that is read when a query runs, not when its options are built:
 * the registry validates every manifest's `entityQuery` at import time, long before boot installs
 * the data layer, and building options needs nothing but the key helpers.
 */
export function createQueryFactories(getContext: () => ReadContext) {
  /** Steps 1 to 3. */
  async function send<T>(
    queryKey: QueryKey,
    signal: AbortSignal,
    fetch: Fetcher<T>,
  ): Promise<Sent<T>> {
    const {
      queryClient,
      generation,
      readEpochs,
      coverage,
      schedule = defaultSchedule,
    } = getContext();
    const hash = hashKey(queryKey);
    const topics = coverage.topicsFor(queryKey);
    const query = queryClient.getQueryCache().find({ queryKey, exact: true });
    if (query && query.getObserversCount() > 0 && topics.length > 0) {
      await coverage.whenCovered(topics, { timeoutMs: COVERAGE_WAIT_MS });
    }
    for (let attempt = 0; ; attempt++) {
      const epoch = readEpochs.current(hash);
      const gen = generation.current();
      const covered = topics.length > 0 && topics.every((t) => coverage.isCovered(t));
      const result = await fetch(signal);
      const epochMoved = readEpochs.current(hash) !== epoch;
      const genMoved = generation.current() !== gen;
      if (!epochMoved && !genMoved) return { result, generation: gen, covered, raced: false };
      if (attempt >= MAX_RESENDS) {
        if (genMoved) {
          // Retryable by the query defaults (status 0): the next attempt starts in the new generation.
          throw new ApiError({
            kind: 'network',
            status: 0,
            message: 'Access changed while loading',
          });
        }
        // Return the last answer, then read once more after the query has settled.
        schedule(() => void readEpochs.invalidate({ queryKey, exact: true }));
        return { result, generation: gen, covered, raced: true };
      }
    }
  }

  function report(
    hash: string,
    sent: Sent<unknown>,
    unchanged: boolean,
    stillValid: () => boolean,
  ): void {
    getContext().persistence?.reportRead(hash, {
      eligible: sent.covered && !sent.raced && !isNoStore(sent.result.response) && unchanged,
      generation: sent.generation,
      stillValid,
    });
  }

  /**
   * The entity of `ref` as a query: key `[module, 'entity', ref]`. One with a `version` goes
   * through the write ledger; one without (a view put together by the server, which only names
   * its `ref`) is returned as read.
   */
  function entityQueryOptions<
    M extends QueryScope,
    T extends { readonly version: number } | { readonly ref: string },
  >(args: {
    module: M;
    ref: string;
    fetch: Fetcher<T>;
  }): QueryOptionsOf<readonly [M, 'entity', string], T> {
    const { module, ref, fetch } = args;
    return {
      queryKey: entityKey(module, ref) as readonly [M, 'entity', string],
      queryFn: async ({
        signal,
        queryKey,
      }: QueryFunctionContext<readonly [M, 'entity', string]>) => {
        const hash = hashKey(queryKey);
        getContext().persistence?.clearRead(hash);
        const sent = await send(queryKey, signal, fetch);
        const value = unwrap(sent.result);
        const { ledger } = getContext();
        if (!isEntityRow(value)) {
          report(hash, sent, true, () => true);
          return value;
        }
        ledger.applyServer(ref, value, sent.generation, hash);
        const stamp = ledger.stamp(ref);
        const derived = (ledger.derive(ref) ?? value) as unknown as T;
        report(hash, sent, sameContent(derived, value), () => ledger.stamp(ref) === stamp);
        return derived;
      },
    };
  }

  /** A list of one REST collection: key `[module, 'list', collection, params]`. */
  function listQueryOptions<T>(args: {
    module: QueryScope;
    collection: string;
    params?: unknown;
    fetch: Fetcher<T>;
    /** Summary rows merge over full entities; newer versions trigger an entity read. */
    partialRows?: boolean;
  }): QueryOptionsOf<readonly unknown[], T> {
    const { module, collection, params, fetch, partialRows = false } = args;
    return {
      queryKey: listKey(module, collection, params),
      queryFn: async ({ signal, queryKey }: QueryFunctionContext) => {
        const hash = hashKey(queryKey);
        getContext().persistence?.clearRead(hash);
        const sent = await send(queryKey, signal, fetch);
        const value = unwrap(sent.result);
        return deriveList(value, sent, hash, true, { module, partialRows });
      },
    };
  }

  /**
   * Offer list snapshots to the ledger and return any pending patches over them. With
   * `partialRows`, rows (summaries) merge over a full base, and a row newer than the base
   * invalidates that entity's query so the fields the row lacks are read again (WK1b D4).
   */
  function deriveList<T>(
    value: T,
    sent: Sent<unknown>,
    hash: string,
    eligible: boolean,
    partial: { module: QueryScope; partialRows: boolean } = { module: 'shell', partialRows: false },
  ): T {
    const { ledger, readEpochs, generation } = getContext();
    const rows = listRows(value).flatMap((row) => {
      const ref = rowRef(row);
      return ref === undefined || !isEntityRow(row) ? [] : [{ ref, snapshot: row }];
    });
    const { module, partialRows } = partial;
    const refresh = new Set(
      rows
        .filter(({ ref, snapshot }) => {
          const version = ledger.baseVersion(ref);
          return (
            partialRows &&
            sent.generation === generation.current() &&
            version !== undefined &&
            snapshot.version > version
          );
        })
        .map(({ ref }) => ref),
    );
    ledger.applyServerMany(rows, sent.generation, hash, partialRows);
    if (refresh.size > 0)
      void readEpochs.invalidate({
        predicate: (q) => {
          const key = parseQueryKey(q.queryKey);
          return key?.kind === 'entity' && key.module === module && refresh.has(key.ref);
        },
      });
    let data = value;
    const stamps = new Map<string, number>();
    for (const { ref, snapshot } of rows) {
      stamps.set(ref, ledger.stamp(ref));
      const d = ledger.derive(ref);
      if (d !== undefined && !sameContent(d, snapshot)) data = replaceRow(data, ref, d);
    }
    report(hash, sent, eligible && data === value, () =>
      [...stamps].every(([ref, s]) => ledger.stamp(ref) === s),
    );
    return data;
  }

  /** Infinite lists share read guards with lists; their pages are never persisted (UI3 D7). */
  function infiniteListQueryOptions<TPage, TParam>(args: {
    module: QueryScope;
    collection: string;
    params?: unknown;
    fetch: (pageParam: TParam, signal: AbortSignal) => Promise<FetchResultLike<TPage>>;
    initialPageParam: TParam;
    getNextPageParam: (lastPage: TPage) => TParam | undefined | null;
  }): InfiniteListQueryOptionsOf<TPage, TParam> {
    const { module, collection, params, fetch, initialPageParam, getNextPageParam } = args;
    return {
      queryKey: listKey(module, collection, params),
      initialPageParam,
      getNextPageParam,
      queryFn: async ({ signal, queryKey, pageParam }) => {
        const hash = hashKey(queryKey);
        getContext().persistence?.clearRead(hash);
        const sent = await send(queryKey, signal, (signal) => fetch(pageParam, signal));
        return deriveList(unwrap(sent.result), sent, hash, false);
      },
    };
  }

  /** Auxiliary data (counters, backlinks, inbox, …): key `[module, 'aux', name, params]`. */
  function auxQueryOptions<T>(args: {
    module: QueryScope;
    name: string;
    params?: unknown;
    fetch: Fetcher<T>;
  }): QueryOptionsOf<readonly unknown[], T> {
    const { module, name, params, fetch } = args;
    return {
      queryKey: auxKey(module, name, params),
      queryFn: async ({ signal, queryKey }: QueryFunctionContext) => {
        const hash = hashKey(queryKey);
        getContext().persistence?.clearRead(hash);
        const sent = await send(queryKey, signal, fetch);
        const value = unwrap(sent.result);
        report(hash, sent, true, () => true);
        return value;
      },
    };
  }

  return { entityQueryOptions, listQueryOptions, infiniteListQueryOptions, auxQueryOptions };
}

export type QueryFactories = ReturnType<typeof createQueryFactories>;
