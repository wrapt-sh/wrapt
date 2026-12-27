/**
 * Default-deny persistence (ADR-0021 §4, plan D10).
 *
 * A query is written to IndexedDB only if all of these hold:
 *
 * - its key family is on the `persist` allow-list of a visible module (never analytics, search,
 *   inbox bodies, proposal payloads or comments, whatever a manifest says);
 * - **provenance**: its cached value is exactly the payload of an eligible GET, unchanged since.
 *   A GET is eligible when a factory `queryFn` sent it (queries.ts) as a covered read in the
 *   current authorization generation, without `Cache-Control: no-store`, and returned the payload
 *   exactly as received (not a value the write ledger changed). A `QueryCache` subscriber
 *   applies this on every fetch `success`; any manual `success` (`setQueryData` from the ledger,
 *   a mutation, inline realtime data, a list-row copy) makes the query ineligible until its next
 *   eligible fetch. Queries not built by the factories are never eligible;
 * - it is not invalidated (its data may lack a change the stored `feed_seq` already covers);
 * - the user is not a guest.
 *
 * Mutations are never persisted. The last processed `feed_seq` is stored with the cache, so the
 * first `hello` after a reload can resume from it.
 */
import { hashKey, type Query, type QueryClient, type QueryKey } from '@tanstack/react-query';
import {
  persistQueryClientSave,
  type PersistedClient,
  type Persister,
} from '@tanstack/react-query-persist-client';
import { createStore, del, get, set } from 'idb-keyval';
import { parseQueryKey } from '@wrapt/api-client/query';
import type { PersistKey } from '@/shell/sdk/manifest';
import type { ReadReport, ReadReporter } from './queries';
import type { Generation } from './write-ledger';

/** The three IndexedDB operations the persister needs; tests pass an in-memory one. */
export interface KeyValueStore {
  get: (key: string) => Promise<unknown>;
  set: (key: string, value: unknown) => Promise<void>;
  del: (key: string) => Promise<void>;
}

/** `wrapt` database, `query-cache` object store (one key). */
export function createIdbStore(): KeyValueStore {
  const store = createStore('harness', 'query-cache');
  return {
    get: (key) => get(key, store),
    set: (key, value) => set(key, value, store),
    del: (key) => del(key, store),
  };
}

/**
 * Deletes the persisted query cache without an authenticated boot (a cold-start 401, before the
 * data layer and its clear hook exist). Best effort: a blocked database has nothing to clear.
 */
export async function clearPersistedStore(store: KeyValueStore = createIdbStore()): Promise<void> {
  try {
    await store.del(PERSIST_KEY);
  } catch {
    // Nothing to remove.
  }
}

/** An in-memory store (tests, stories). */
export function createMemoryStore(): KeyValueStore & { dump: () => Map<string, unknown> } {
  const data = new Map<string, unknown>();
  return {
    get: (key) => Promise.resolve(data.get(key)),
    set: (key, value) => {
      data.set(key, structuredClone(value));
      return Promise.resolve();
    },
    del: (key) => {
      data.delete(key);
      return Promise.resolve();
    },
    dump: () => data,
  };
}

/** At most one snapshot write per this many ms (trailing). */
export const SAVE_INTERVAL_MS = 1000;

export const PERSIST_KEY = 'wrapt-query-cache';
/** 24 hours. */
export const MAX_AGE_MS = 24 * 60 * 60 * 1000;

interface Record {
  client: PersistedClient;
  feedSeq?: number | undefined;
  /** The authorization context the snapshot was saved under (a fingerprint, see `authorizationContext`). */
  context?: string | undefined;
}

export interface AppPersister extends Persister {
  /**
   * The `feed_seq` saved with the cache, when it was saved with this `buster` (and `context`, when
   * given) and is not too old.
   */
  readFeedSeq: (
    buster: string,
    maxAgeMs?: number,
    now?: number,
    context?: string,
  ) => Promise<number | undefined>;
  /** The stored record as it is: snapshot, cursor and authorization context. */
  readRecord: () => Promise<Record | undefined>;
  /** Removes the persisted queries with these hashes. */
  dropQueries: (hashes: ReadonlySet<string>) => Promise<void>;
}

/**
 * The IndexedDB persister: the whole client under one key, written one operation at a time.
 * `getFeedSeq` is read at every save.
 */
export function createPersister(
  store: KeyValueStore,
  options: { getFeedSeq?: () => number | undefined; getContext?: () => string | undefined } = {},
): AppPersister {
  let chain: Promise<unknown> = Promise.resolve();
  const enqueue = <T>(op: () => Promise<T>): Promise<T> => {
    const next = chain.then(op, op);
    chain = next.catch(() => undefined);
    return next;
  };
  const read = async (): Promise<Record | undefined> => {
    const r = (await store.get(PERSIST_KEY)) as Record | undefined;
    return r?.client ? r : undefined;
  };
  return {
    // The cursor is read here, synchronously with the snapshot the caller just dehydrated, not
    // when the queued write runs: a change processed in between must not pair a newer cursor
    // with this older snapshot (a reload would skip that change).
    persistClient: (client) => {
      const feedSeq = options.getFeedSeq?.();
      const context = options.getContext?.();
      return enqueue(() => store.set(PERSIST_KEY, { client, feedSeq, context }));
    },
    restoreClient: () => enqueue(async () => (await read())?.client),
    removeClient: () => enqueue(() => store.del(PERSIST_KEY)),
    readFeedSeq: (buster, maxAgeMs = MAX_AGE_MS, now = Date.now(), context) =>
      enqueue(async () => {
        const r = await read();
        if (!r || r.client.buster !== buster || now - r.client.timestamp > maxAgeMs) {
          return undefined;
        }
        if (context !== undefined && r.context !== context) return undefined;
        return r.feedSeq;
      }),
    readRecord: () => enqueue(read),
    dropQueries: (hashes) =>
      enqueue(async () => {
        const r = await read();
        if (!r) return;
        const queries = r.client.clientState.queries.filter((q) => !hashes.has(q.queryHash));
        if (queries.length === r.client.clientState.queries.length) return;
        await store.set(PERSIST_KEY, {
          ...r,
          client: { ...r.client, clientState: { ...r.client.clientState, queries } },
        });
      }),
  };
}

/** Kinds that are never persisted, whatever a manifest lists (ADR-0021 §4). */
const NEVER = new Set(['analytics', 'search', 'inbox', 'proposals', 'comments']);

function allowed(queryKey: QueryKey, keys: readonly PersistKey[]): boolean {
  const k = parseQueryKey(queryKey);
  if (!k || k.module === 'shell') return false;
  if (k.kind === 'list' && NEVER.has(k.collection)) return false;
  if (k.kind === 'aux' && NEVER.has(k.name)) return false;
  return keys.some((p) => {
    if (k.kind === 'entity') return p === `${k.module}.entity`;
    if (k.kind === 'list') return p === `${k.module}.list`;
    return p === `${k.module}.aux.${k.name}`;
  });
}

export interface PersistenceConfig {
  generation: Generation;
  store: KeyValueStore;
  release: string;
  userId: string;
  /**
   * The authorization context of this session (`authorizationContext(bootstrap)`): saved with
   * every snapshot; a snapshot saved under another context is deleted, not restored.
   */
  context?: string;
  /** The `persist` entries of the manifests the viewer can see. */
  persistKeys: () => readonly PersistKey[];
  isGuest: () => boolean;
}

export interface Persistence extends ReadReporter {
  persister: AppPersister;
  /**
   * `release:userId`. The buster only separates releases and users at the library level; whether
   * the stored data is still allowed is decided by the authorization context stored beside it,
   * which also changes on a role, data-class, feature or module change.
   */
  buster: string;
  maxAge: number;
  /** Options for `PersistQueryClientProvider` (boot wiring). */
  persistOptions: {
    persister: Persister;
    maxAge: number;
    buster: string;
    dehydrateOptions: {
      shouldDehydrateQuery: (query: Query) => boolean;
      shouldDehydrateMutation: () => boolean;
    };
  };
  shouldDehydrateQuery: (query: Query) => boolean;
  shouldDehydrateMutation: () => boolean;
  /** Installs the `QueryCache` subscriber; returns its unsubscribe function. */
  trackEligibility: (queryClient: QueryClient) => () => void;
  /** Quarantine: these queries are never eligible until their next eligible fetch. */
  markIneligible: (keys: readonly QueryKey[]) => void;
  /** Removes these queries from IndexedDB (and makes them ineligible). */
  drop: (keys: readonly QueryKey[]) => Promise<void>;
  /**
   * Starts saving: a cache event schedules one write `SAVE_INTERVAL_MS` later (events in between
   * join it), and the snapshot is computed when the write runs, not when it was scheduled, so a
   * `drop`, a quarantine or `clearAll` in between is never undone. Returns a stop function that
   * also cancels a pending write.
   */
  startSaving: (queryClient: QueryClient) => () => void;
  /** Sign-out, 401, user change: cancels a pending write, empties the store and every eligibility. */
  clearAll: () => Promise<void>;
  isEligible: (queryKey: QueryKey) => boolean;
  /** The realtime client supplies the last processed `feed_seq`. */
  setFeedSeqSource: (fn: () => number | undefined) => void;
  /** The `feed_seq` saved with the restored cache, for the realtime client's first `hello`. */
  restoredFeedSeq: () => Promise<number | undefined>;
}

export function createPersistence(config: PersistenceConfig): Persistence {
  const { generation, store } = config;
  const buster = `${config.release}:${config.userId}`;
  let feedSeqSource: () => number | undefined = () => undefined;
  const context = config.context ?? '';
  const base = createPersister(store, {
    getFeedSeq: () => feedSeqSource(),
    getContext: () => context,
  });
  const eligible = new Set<string>();
  const reports = new Map<string, ReadReport>();

  let pendingSave: ReturnType<typeof setTimeout> | undefined;
  const cancelSave = (): void => {
    if (pendingSave !== undefined) clearTimeout(pendingSave);
    pendingSave = undefined;
  };

  const persister: AppPersister = {
    ...base,
    // Restore applies the *current* authorization, before anything is hydrated: a guest never
    // restores, a snapshot saved under another authorization context is deleted, and only the
    // queries the visible manifests allow-list now are hydrated. A restored query was persisted
    // only after an eligible read: it stays eligible until something writes it by hand or
    // refetches it.
    restoreClient: async () => {
      const record = await base.readRecord();
      if (!record) return undefined;
      if (config.isGuest() || record.context !== context) {
        await base.removeClient();
        return undefined;
      }
      const keys = config.persistKeys();
      const queries = record.client.clientState.queries.filter((q) => allowed(q.queryKey, keys));
      if (queries.length !== record.client.clientState.queries.length) {
        const dropped = new Set(
          record.client.clientState.queries
            .filter((q) => !queries.includes(q))
            .map((q) => q.queryHash),
        );
        await base.dropQueries(dropped);
      }
      for (const q of queries) eligible.add(q.queryHash);
      return { ...record.client, clientState: { ...record.client.clientState, queries } };
    },
  };

  const shouldDehydrateQuery = (query: Query): boolean =>
    query.state.status === 'success' &&
    !query.state.isInvalidated &&
    !config.isGuest() &&
    eligible.has(query.queryHash) &&
    allowed(query.queryKey, config.persistKeys());
  const shouldDehydrateMutation = (): boolean => false;
  const maxAge = MAX_AGE_MS;

  const persistOptions = {
    persister,
    maxAge,
    buster,
    dehydrateOptions: { shouldDehydrateQuery, shouldDehydrateMutation },
  };

  return {
    persister,
    buster,
    maxAge,
    persistOptions,
    shouldDehydrateQuery,
    shouldDehydrateMutation,

    reportRead: (hash, report) => void reports.set(hash, report),
    clearRead: (hash) => void reports.delete(hash),

    trackEligibility(queryClient) {
      return queryClient.getQueryCache().subscribe((event) => {
        const hash = event.query.queryHash;
        if (event.type === 'removed') {
          if (eligible.delete(hash))
            void persister.dropQueries(new Set([hash])).catch(() => undefined);
          reports.delete(hash);
          return;
        }
        if (event.type !== 'updated' || event.action.type !== 'success') return;
        const report = reports.get(hash);
        reports.delete(hash);
        if (
          !event.action.manual &&
          report?.eligible === true &&
          report.generation === generation.current() &&
          report.stillValid()
        ) {
          eligible.add(hash);
        } else if (eligible.delete(hash)) {
          // A manual write (an optimistic edit, a realtime copy) made a persisted query
          // ineligible: its stored copy goes now, not at the next coalesced save.
          void persister.dropQueries(new Set([hash])).catch(() => undefined);
        }
      });
    },
    markIneligible(keys) {
      for (const key of keys) {
        const hash = hashKey(key);
        eligible.delete(hash);
        reports.delete(hash);
      }
    },
    async drop(keys) {
      const hashes = new Set(keys.map((k) => hashKey(k)));
      for (const h of hashes) {
        eligible.delete(h);
        reports.delete(h);
      }
      await persister.dropQueries(hashes);
    },
    startSaving(queryClient) {
      let stopped = false;
      const schedule = (): void => {
        if (stopped || pendingSave !== undefined) return;
        pendingSave = setTimeout(() => {
          pendingSave = undefined;
          if (stopped) return;
          // The dehydrated snapshot is built here, at write time, from the current eligibility.
          void persistQueryClientSave({ queryClient, ...persistOptions }).catch(() => undefined);
        }, SAVE_INTERVAL_MS);
      };
      const unsubscribe = queryClient.getQueryCache().subscribe(schedule);
      return () => {
        stopped = true;
        unsubscribe();
        cancelSave();
      };
    },
    async clearAll() {
      cancelSave();
      eligible.clear();
      reports.clear();
      await persister.removeClient();
    },
    isEligible: (key) => eligible.has(hashKey(key)),
    setFeedSeqSource: (fn) => {
      feedSeqSource = fn;
    },
    restoredFeedSeq: () =>
      config.isGuest()
        ? Promise.resolve(undefined)
        : persister.readFeedSeq(buster, maxAge, Date.now(), context),
  };
}
