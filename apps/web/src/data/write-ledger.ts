/**
 * The write ledger, the authorization generation and the read epochs (plan D19, D25, D26,
 * D13).
 *
 * **One writer for entity copies.** For each ref the ledger keeps a committed *base* (the newest
 * server snapshot) and the ordered *pending patches*. Every cached copy of the ref (the entity
 * query and each cached list row that holds it) is *derived*: base plus pending patches, in
 * order. Only the ledger writes those copies, so nothing is ever "restored": a failed write
 * removes its patch and the copies are derived again from the newest server state.
 *
 * **Generation.** A global counter advanced by every quarantine. A snapshot read in an older
 * generation is discarded; a newer generation outranks a higher version (a redacted answer with
 * an unchanged version replaces what is stale). `purge` drops the entries of quarantined refs.
 *
 * **Read epochs.** `readEpochs.invalidate(filters)` is the app's one invalidation operation: it
 * advances the epoch of every matching query before asking TanStack to invalidate, so a factory
 * `queryFn` can tell that an invalidation happened while its request was out, even when TanStack
 * coalesced the invalidation into the running fetch.
 */
import {
  hashKey,
  replaceEqualDeep,
  type InvalidateQueryFilters,
  type QueryClient,
  type QueryKey,
} from '@tanstack/react-query';
import { listRows, parseQueryKey, replaceRow, rowRef } from '@wrapt/api-client/query';

/** An entity snapshot: an object with a numeric `version` (ADR-0004). */
export type EntityRow = Record<string, unknown> & { version: number };

/** Whether a value is an entity snapshot the ledger can hold. */
export function isEntityRow(x: unknown): x is EntityRow {
  return (
    typeof x === 'object' &&
    x !== null &&
    !Array.isArray(x) &&
    typeof (x as { version?: unknown }).version === 'number'
  );
}

/** The authorization generation (plan D25). */
export interface Generation {
  current: () => number;
  /** Called by every quarantine. */
  advance: () => number;
}

export function createGeneration(): Generation {
  let n = 0;
  return {
    current: () => n,
    advance: () => ++n,
  };
}

/**
 * Whether two snapshots have the same content. Two reads of one version (an entity fetch and the
 * same row of a list fetch) are different objects with equal content; writing one over the other
 * changes nothing visible but would make the overwritten query ineligible for persistence (D10).
 */
export function sameContent(a: unknown, b: unknown): boolean {
  return a === b || replaceEqualDeep(a, b) === a;
}

/** How long a settled `Idempotency-Key` still counts as ours for the echo check (plan D13). */
export const SETTLED_WINDOW_MS = 60_000;

interface Patch {
  id: number;
  fields: Record<string, unknown>;
  clientKey: string;
  /** The generation the request was last sent in; `undefined` until it is sent. */
  sentGeneration: number | undefined;
}

interface Entry {
  base: EntityRow | undefined;
  baseGeneration: number;
  patches: Patch[];
  /** `base` with `patches` applied; the same object as `base` when there are none. */
  derived: EntityRow | undefined;
  stamp: number;
}

export interface SettleResult {
  /** The patch was still in the ledger (not purged or evicted). Nothing was written when false. */
  live: boolean;
  /** It was the ref's last pending patch. */
  last: boolean;
  /** The request was sent in an older generation: its response was not applied (D25). */
  stale: boolean;
}

export interface WriteLedgerOptions {
  generation: Generation;
  now?: () => number;
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** RFC 7386: merge objects recursively, replace other values, and delete null members. */
function applyFields(row: unknown, fields: Record<string, unknown>): EntityRow {
  const next: Record<string, unknown> = isObject(row) ? { ...row } : {};
  for (const [k, v] of Object.entries(fields)) {
    if (v === null) Reflect.deleteProperty(next, k);
    else
      Object.defineProperty(next, k, {
        value: isObject(v) ? applyFields(next[k], v) : v,
        enumerable: true,
        configurable: true,
        writable: true,
      });
  }
  return next as EntityRow;
}

export interface WriteLedger {
  /**
   * Offers a server snapshot (an entity fetch, a list row, a mutation response, a 412 `current`,
   * inline realtime data). Returns whether it became the base. `skip` is the hash of the query
   * whose own `queryFn` is calling, so the ledger does not write that query's data behind it.
   */
  applyServer: (ref: string, snapshot: unknown, generation: number, skip?: string) => boolean;
  /** `applyServer` for many rows with one pass over the cache. */
  applyServerMany: (
    snapshots: readonly { ref: string; snapshot: unknown }[],
    generation: number,
    skip?: string,
    partialRows?: boolean,
  ) => void;
  /** The value every copy of `ref` shows, or `undefined` without a base. */
  derive: (ref: string) => EntityRow | undefined;
  /** Changes whenever the entry of `ref` changes; -1 without an entry. */
  stamp: (ref: string) => number;
  /** The base's version (what `If-Match` carries), if any. */
  baseVersion: (ref: string) => number | undefined;
  /** Appends a pending patch and re-derives every copy at once. Returns the patch id. */
  addPending: (ref: string, fields: Record<string, unknown>, clientKey: string) => number;
  /** Records that the patch's request starts now; returns the generation it is sent in. */
  markSent: (ref: string, patchId: number) => number;
  /** Whether the patch is still in the ledger (a purge or eviction removes it). */
  hasPatch: (ref: string, patchId: number) => boolean;
  /** Removes the patch (applying the response or `current` when given) and re-derives. */
  settle: (ref: string, patchId: number, outcome?: { snapshot?: unknown }) => SettleResult;
  /** `deleted`, `archived`, `merged`: drops the entry. */
  evict: (ref: string) => void;
  /** Quarantine (D25): drops bases and pending patches; callbacks of in-flight writes write nothing. */
  purge: (refs: Iterable<string>) => void;
  /** Own echo check (D13): a pending `Idempotency-Key` or one settled in the last 60 s. */
  isPendingOrRecent: (clientKey: string) => boolean;
  /** Whether the ref has a pending optimistic write. */
  hasPending: (ref: string) => boolean;
  /** Attach deferred a realtime invalidation of `ref` (D19). */
  markDeferred: (ref: string) => void;
  isDeferred: (ref: string) => boolean;
  /** Registers the `attachment.settled(ref)` callback; returns the unregister function. */
  onSettled: (handler: (ref: string) => void) => () => void;
  /** Calls the registered handlers (the hook calls it after its invalidations). */
  notifySettled: (ref: string) => void;
  /** Drops entries without pending patches that no cached query holds. */
  gc: () => void;
  /** Number of entries (tests). */
  size: () => number;
}

export function createWriteLedger(
  queryClient: QueryClient,
  { generation, now = () => Date.now() }: WriteLedgerOptions,
): WriteLedger {
  const entries = new Map<string, Entry>();
  const pendingKeys = new Map<string, string>(); // clientKey -> ref
  const recentKeys = new Map<string, number>(); // clientKey -> expiry
  const deferred = new Set<string>();
  const handlers = new Set<(ref: string) => void>();
  let stampCounter = 0;
  let patchCounter = 0;

  const cache = queryClient.getQueryCache();

  const recompute = (e: Entry): void => {
    e.stamp = ++stampCounter;
    if (!e.base) {
      e.derived = undefined;
      return;
    }
    e.derived = e.patches.reduce<EntityRow>((row, p) => applyFields(row, p.fields), e.base);
  };

  /** Writes the derived value of each ref into every cached copy that differs. */
  const flush = (refs: Iterable<string>, skip?: string): void => {
    const set = new Set(refs);
    if (set.size === 0) return;
    for (const q of cache.getAll()) {
      if (q.queryHash === skip) continue;
      const parsed = parseQueryKey(q.queryKey);
      if (!parsed || q.state.data === undefined) continue;
      const data: unknown = q.state.data;
      let next: unknown = data;
      if (parsed.kind === 'entity') {
        if (!set.has(parsed.ref)) continue;
        // Another view of the same ref (a contact as the Directory sees it) has no version: a copy
        // of the row would replace it with a different shape.
        const d = isEntityRow(data) ? entries.get(parsed.ref)?.derived : undefined;
        if (d && !sameContent(data, d)) next = d;
      } else if (parsed.kind === 'list') {
        // One ref -> first row map per list (replacing a row never moves another ref's row).
        const rowsByRef = new Map<string, unknown>();
        for (const r of listRows(data)) {
          const key = rowRef(r);
          if (key !== undefined && !rowsByRef.has(key)) rowsByRef.set(key, r);
        }
        for (const ref of set) {
          const d = entries.get(ref)?.derived;
          if (!d) continue;
          const row = rowsByRef.get(ref);
          if (row !== undefined && !sameContent(row, d)) next = replaceRow(next, ref, d);
        }
      }
      if (next !== data) {
        // Keep `dataUpdatedAt`: a derived copy is not a newer read (staleness, D26 coverage).
        queryClient.setQueryData(q.queryKey, next, { updatedAt: q.state.dataUpdatedAt });
      }
    }
  };

  const cachedBase = (ref: string): EntityRow | undefined => {
    let fromList: EntityRow | undefined;
    for (const q of cache.getAll()) {
      const parsed = parseQueryKey(q.queryKey);
      if (!parsed || q.state.data === undefined) continue;
      if (parsed.kind === 'entity' && parsed.ref === ref && isEntityRow(q.state.data)) {
        return q.state.data;
      }
      if (parsed.kind === 'list' && fromList === undefined) {
        const row = listRows(q.state.data).find((r) => rowRef(r) === ref);
        if (isEntityRow(row)) fromList = row;
      }
    }
    return fromList;
  };

  /** Updates the entry; returns whether the snapshot became the base. No cache writes. */
  const offer = (ref: string, snapshot: unknown, gen: number, partialRows = false): boolean => {
    if (gen < generation.current() || !isEntityRow(snapshot)) return false;
    const e = entries.get(ref);
    if (!e) {
      const fresh: Entry = {
        base: snapshot,
        baseGeneration: gen,
        patches: [],
        derived: snapshot,
        stamp: 0,
      };
      recompute(fresh);
      entries.set(ref, fresh);
      return true;
    }
    const newer =
      gen > e.baseGeneration ||
      (gen === e.baseGeneration && (e.base === undefined || snapshot.version >= e.base.version));
    if (!newer) return false;
    // The same content again (a second read of the version): nothing changes, so no copy is
    // rewritten and no stamp moves (a persistable read stays persistable, D10).
    const next = partialRows && gen === e.baseGeneration ? { ...e.base, ...snapshot } : snapshot;
    if (gen === e.baseGeneration && e.base !== undefined && sameContent(e.base, next)) {
      return false;
    }
    e.base = next;
    e.baseGeneration = gen;
    recompute(e);
    return true;
  };

  const forgetKeys = (ref: string): void => {
    for (const [k, r] of pendingKeys) if (r === ref) pendingKeys.delete(k);
    deferred.delete(ref);
  };

  const heldRefs = (): Set<string> => {
    const held = new Set<string>();
    for (const q of cache.getAll()) {
      const parsed = parseQueryKey(q.queryKey);
      if (!parsed) continue;
      if (parsed.kind === 'entity') held.add(parsed.ref);
      else if (parsed.kind === 'list') {
        for (const r of listRows(q.state.data)) {
          const ref = rowRef(r);
          if (ref !== undefined) held.add(ref);
        }
      }
    }
    return held;
  };

  return {
    applyServer(ref, snapshot, gen, skip) {
      const changed = offer(ref, snapshot, gen);
      if (changed) flush([ref], skip);
      return changed;
    },
    applyServerMany(snapshots, gen, skip, partialRows) {
      const changed: string[] = [];
      for (const { ref, snapshot } of snapshots)
        if (offer(ref, snapshot, gen, partialRows)) changed.push(ref);
      flush(changed, skip);
    },
    derive: (ref) => entries.get(ref)?.derived,
    stamp: (ref) => entries.get(ref)?.stamp ?? -1,
    baseVersion: (ref) => entries.get(ref)?.base?.version,

    addPending(ref, fields, clientKey) {
      let e = entries.get(ref);
      if (!e) {
        e = {
          base: cachedBase(ref),
          baseGeneration: generation.current(),
          patches: [],
          derived: undefined,
          stamp: 0,
        };
        entries.set(ref, e);
      } else if (!e.base) {
        e.base = cachedBase(ref);
      }
      const patch: Patch = {
        id: ++patchCounter,
        fields,
        clientKey,
        sentGeneration: undefined,
      };
      e.patches.push(patch);
      pendingKeys.set(clientKey, ref);
      recompute(e);
      flush([ref]);
      return patch.id;
    },
    markSent(ref, patchId) {
      const gen = generation.current();
      const patch = entries.get(ref)?.patches.find((p) => p.id === patchId);
      if (patch) patch.sentGeneration = gen;
      return gen;
    },
    hasPatch: (ref, patchId) => entries.get(ref)?.patches.some((p) => p.id === patchId) ?? false,

    settle(ref, patchId, outcome = {}) {
      const e = entries.get(ref);
      const idx = e?.patches.findIndex((p) => p.id === patchId) ?? -1;
      if (!e || idx < 0) return { live: false, last: false, stale: false };
      const [patch] = e.patches.splice(idx, 1);
      if (!patch) return { live: false, last: false, stale: false };
      const sent = patch.sentGeneration ?? generation.current();
      const stale = sent !== generation.current();
      if (outcome.snapshot !== undefined && !stale) offer(ref, outcome.snapshot, sent);
      pendingKeys.delete(patch.clientKey);
      recentKeys.set(patch.clientKey, now() + SETTLED_WINDOW_MS);
      recompute(e);
      flush([ref]);
      return { live: true, last: e.patches.length === 0, stale };
    },

    evict(ref) {
      entries.delete(ref);
      forgetKeys(ref);
    },
    purge(refs) {
      for (const ref of refs) {
        entries.delete(ref);
        forgetKeys(ref);
      }
    },

    isPendingOrRecent(clientKey) {
      if (pendingKeys.has(clientKey)) return true;
      const expiry = recentKeys.get(clientKey);
      if (expiry === undefined) return false;
      if (expiry > now()) return true;
      recentKeys.delete(clientKey);
      return false;
    },
    hasPending: (ref) => (entries.get(ref)?.patches.length ?? 0) > 0,
    markDeferred: (ref) => void deferred.add(ref),
    isDeferred: (ref) => deferred.has(ref),
    onSettled(handler) {
      handlers.add(handler);
      return () => void handlers.delete(handler);
    },
    notifySettled(ref) {
      deferred.delete(ref);
      for (const h of [...handlers]) h(ref);
    },
    gc() {
      const held = heldRefs();
      for (const [ref, e] of entries) {
        if (e.patches.length === 0 && !held.has(ref)) entries.delete(ref);
      }
      const t = now();
      for (const [k, expiry] of recentKeys) if (expiry <= t) recentKeys.delete(k);
    },
    size: () => entries.size,
  };
}

export interface ReadEpochs {
  /** The epoch of a query (by hash); 0 until its first invalidation. */
  current: (queryHash: string) => number;
  /** The app's one invalidation operation (plan D26). */
  invalidate: (filters?: InvalidateQueryFilters) => Promise<void>;
  /** Stops listening to the cache. */
  dispose: () => void;
}

export function createReadEpochs(queryClient: QueryClient): ReadEpochs {
  const epochs = new Map<string, number>();
  const cache = queryClient.getQueryCache();
  // A removed query starts again at 0 if it is rebuilt: nothing reads its epoch across that.
  const off = cache.subscribe((event) => {
    if (event.type === 'removed') epochs.delete(event.query.queryHash);
  });
  return {
    current: (hash) => epochs.get(hash) ?? 0,
    invalidate(filters) {
      for (const q of cache.findAll(filters)) {
        epochs.set(q.queryHash, (epochs.get(q.queryHash) ?? 0) + 1);
      }
      return queryClient.invalidateQueries(filters, { cancelRefetch: true });
    },
    dispose: off,
  };
}

/** The hash TanStack uses for a key (re-exported so callers need not import it). */
export const hashQueryKey = (key: QueryKey): string => hashKey(key);
