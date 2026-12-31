/**
 * `attachToQueryClient`: the bridge between the realtime client and a TanStack `QueryClient`
 * (ADR-0021 §2, plan 4.2, D12, D13, D19, D25, D26). It
 *
 * - subscribes the topics of every observed query (reference-counted, collapsed to the
 *   collection above 50 entity topics, expanded again at 40);
 * - applies `change`, `notify`, `resync` and `error` frames to the cache by the rules of the ADR;
 * - quarantines revoked data (`resync acl_changed`, `error forbidden`);
 * - re-reads queries fetched before their topic was covered (D26);
 * - polls while the socket is in `fallback`.
 *
 * It imports `@tanstack/query-core` only, never React.
 */
import type { InvalidateQueryFilters, Query, QueryClient, QueryKey } from '@tanstack/query-core';
import { auxKey, parseQueryKey, type ParsedQueryKey } from '../query/keys.ts';
import { listRows, removeRow, replaceRow, rowRef } from '../query/rows.ts';
import type { RealtimeClient } from './client.ts';
import type { ChangeFrame, ErrorFrame, NotifyFrame, ResyncFrame } from './protocol.ts';
import {
  activityTopic,
  collectionTopic,
  entityTopic,
  linksTopic,
  parseTopic,
  USER_TOPIC,
  type Topic,
} from './topics.ts';

/** What the bridge needs from the manifests. */
export interface RealtimeRegistry {
  /** The topics a query depends on. Defaults to `defaultTopicsFor`. */
  topicsFor?: (queryKey: QueryKey) => Topic[];
  /** The module and REST collection of an entity ref (by prefix), or `undefined`. */
  entityFor: (ref: string) => { module: string; collection: string } | undefined;
  /**
   * The row fields a list or aggregate query depends on (its filter, sort, grouping and any
   * derived value it holds), or `undefined` when unknown (PF-18). A `change` frame that lists
   * its changed `fields` and carries the row inline refetches only the queries whose answer
   * intersects those fields; an unknown answer always refetches. Default: unknown.
   */
  listDependsOn?: (queryKey: QueryKey) => readonly string[] | undefined;
}

/** The app's pending mutations (own echo, plan D13, and deferral, D19). */
export interface PendingMutations {
  /** Whether `clientKey` is the `Idempotency-Key` of a pending mutation or one settled in the last 60 s. */
  isPendingOrRecent: (clientKey: string) => boolean;
  /** Whether the ref has a pending optimistic write. */
  hasPending: (ref: string) => boolean;
}

export interface AttachOptions {
  pending?: PendingMutations;
  /** A realtime invalidation of `ref` was deferred because it has pending writes; call `settled(ref)` later. */
  onDeferred?: (ref: string) => void;
  /** Inline `change.data`; when given, attach writes nothing for it (the app's ledger does). */
  writeEntity?: (
    ref: string,
    data: unknown,
    info: { module: string; collection: string; version: number },
  ) => void;
  /** Called for `deleted`, `archived` and `merged` before attach touches the entity key and lists. */
  evictEntity?: (ref: string) => void;
  /** Called first when data is being quarantined (purge the ledger, advance the generation, mark ineligible). */
  quarantine?: (info: { keys: QueryKey[]; refs: string[] }) => void;
  /** The keys affected by a `resync`; the app drops their persisted entries. */
  onResync?: (keys: QueryKey[]) => void;
  /** `notify identity.grant.changed` on `user:me`. */
  onGrantChanged?: () => void;
  /**
   * Performs every invalidation attach makes (changes, debounced lists, coverage, notify,
   * non-ACL resync, fallback polling, `settled`). The app uses it to advance read epochs before
   * TanStack coalesces. Without it attach calls `queryClient.invalidateQueries` itself.
   */
  invalidate?: (filters: InvalidateQueryFilters) => Promise<void>;
  now?: () => number;
  setTimeout?: (fn: () => void, ms: number) => object | number;
  clearTimeout?: (handle: object | number) => void;
}

/** What `attachToQueryClient` returns. */
export interface Attachment {
  /** Releases every subscription and listener. */
  detach: () => void;
  /**
   * Holds the topics of the given query keys (restored queries, plan D12b) without observers.
   * Call before `client.connect()`; call the returned function to release them.
   */
  holdTopicsFor: (queryKeys: readonly QueryKey[]) => () => void;
  /** The pending writes of `ref` settled: invalidate what realtime deferred. */
  settled: (ref: string) => void;
}

const COLLAPSE_ABOVE = 50;
const EXPAND_AT = 40;
const LIST_DEBOUNCE_MS = 250;
const FALLBACK_POLL_MS = 30_000;

/**
 * Aux queries that are aggregates of a collection (no list behind them): they follow the
 * collection topic and refresh with its lists. The shell's Threads nav dot and Home count read
 * `['threads', 'aux', 'counts']` instead of the 200-row list (PF-07).
 */
const COLLECTION_AUX: readonly { module: string; name: string; collection: string }[] = [
  { module: 'threads', name: 'counts', collection: 'threads' },
  // The campaigns calendar and portfolio read every campaign (PRD-12 section 6).
  { module: 'campaigns', name: 'calendar', collection: 'campaigns' },
  { module: 'campaigns', name: 'portfolio', collection: 'campaigns' },
  // The ad-spend import reads (CM6d): a mapping is an event about a campaign, so they follow the
  // campaigns collection. Runs and account changes have no collection of their own to subscribe to.
  { module: 'campaigns', name: 'import-accounts', collection: 'campaigns' },
  { module: 'campaigns', name: 'import-objects', collection: 'campaigns' },
  { module: 'campaigns', name: 'import-unattributed', collection: 'campaigns' },
  { module: 'campaigns', name: 'import-connectors', collection: 'campaigns' },
];

const collectionAuxOf = (k: ParsedQueryKey | undefined): string | undefined =>
  k?.kind === 'aux'
    ? COLLECTION_AUX.find((a) => a.module === k.module && a.name === k.name)?.collection
    : undefined;

/** The default key to topic mapping (plan 4.2). */
export function defaultTopicsFor(queryKey: QueryKey): Topic[] {
  const k = parseQueryKey(queryKey);
  if (!k) return [];
  if (k.kind === 'entity') return [entityTopic(k.ref)];
  if (k.kind === 'list') {
    if (k.module !== 'shell') return [collectionTopic(k.collection)];
    if (k.collection === 'activity') {
      const ref = (k.params as { ref?: unknown } | undefined)?.ref;
      return [activityTopic(typeof ref === 'string' ? ref : undefined)];
    }
    if (k.collection === 'comments') {
      const subject = (k.params as { subject?: unknown } | undefined)?.subject;
      return typeof subject === 'string' ? [activityTopic(subject)] : [];
    }
    if (k.collection === 'inbox' || k.collection === 'proposals') return [USER_TOPIC];
    return [];
  }
  const aggregate = collectionAuxOf(k);
  if (aggregate !== undefined) return [collectionTopic(aggregate)];
  if (k.module === 'shell') {
    if (k.name === 'inbox' || k.name === 'proposal') return [USER_TOPIC];
    if (k.name === 'links' && typeof k.params === 'string') return [linksTopic(k.params)];
  }
  return [];
}

const isLinkEvent = (eventType: string): boolean => eventType.startsWith('graph.link.');

/** Attaches the realtime client to a query client. */
export function attachToQueryClient(
  queryClient: QueryClient,
  client: RealtimeClient,
  registry: RealtimeRegistry,
  options: AttachOptions = {},
): Attachment {
  const cache = queryClient.getQueryCache();
  // The cache's queries are `Query<any, ...>`; the bridge only reads keys and state.
  const asQuery = (q: unknown): Query => q as Query;
  const allQueries = (): Query[] => cache.getAll().map(asQuery);
  const topicsFor = registry.topicsFor ?? defaultTopicsFor;
  const now = options.now ?? (() => Date.now());
  const setTimer = (fn: () => void, ms: number): object | number =>
    options.setTimeout ? options.setTimeout(fn, ms) : globalThis.setTimeout(fn, ms);
  const clearTimer = (h: object | number): void => {
    if (options.clearTimeout) options.clearTimeout(h);
    else globalThis.clearTimeout(h as ReturnType<typeof globalThis.setTimeout>);
  };

  // ---- topic management (reference counts, collapse and expand) ---------------------------
  const wanted = new Map<Topic, number>();
  const effective = new Map<Topic, () => void>();
  const collapsed = new Set<string>();
  const activeQueries = new Map<Query, { release: () => void }>();

  const collectionOfEntityTopic = (topic: Topic): string | undefined => {
    const p = parseTopic(topic);
    return p?.type === 'entity' ? registry.entityFor(p.ref)?.collection : undefined;
  };

  const effectiveTopic = (topic: Topic): Topic => {
    const c = collectionOfEntityTopic(topic);
    return c !== undefined && collapsed.has(c) ? collectionTopic(c) : topic;
  };

  const reconcile = (): void => {
    const counts = new Map<string, number>();
    for (const t of wanted.keys()) {
      const c = collectionOfEntityTopic(t);
      if (c !== undefined) counts.set(c, (counts.get(c) ?? 0) + 1);
    }
    for (const [c, n] of counts) {
      if (!collapsed.has(c) && n > COLLAPSE_ABOVE) collapsed.add(c);
      else if (collapsed.has(c) && n <= EXPAND_AT) collapsed.delete(c);
    }
    for (const c of [...collapsed]) if (!counts.has(c)) collapsed.delete(c);
    const desired = new Set<Topic>();
    for (const t of wanted.keys()) desired.add(effectiveTopic(t));
    // Subscribe first, release after, so coverage never lapses across a collapse or expand.
    for (const t of desired) if (!effective.has(t)) effective.set(t, client.subscribe(t));
    for (const [t, release] of [...effective]) {
      if (desired.has(t)) continue;
      release();
      effective.delete(t);
    }
  };

  const want = (topics: Topic[]): (() => void) => {
    for (const t of topics) wanted.set(t, (wanted.get(t) ?? 0) + 1);
    reconcile();
    let done = false;
    return () => {
      if (done) return;
      done = true;
      for (const t of topics) {
        const n = (wanted.get(t) ?? 0) - 1;
        if (n <= 0) wanted.delete(t);
        else wanted.set(t, n);
      }
      reconcile();
    };
  };

  const activate = (q: Query): void => {
    if (activeQueries.has(q)) return;
    const topics = topicsFor(q.queryKey);
    if (topics.length === 0) return;
    activeQueries.set(q, { release: want(topics) });
  };
  const deactivate = (q: Query): void => {
    const a = activeQueries.get(q);
    if (!a) return;
    activeQueries.delete(q);
    a.release();
  };

  const unsubscribeCache = cache.subscribe((event) => {
    const q = asQuery(event.query);
    switch (event.type) {
      case 'observerAdded':
        activate(q);
        break;
      case 'observerRemoved':
        if (q.getObserversCount() === 0) deactivate(q);
        break;
      case 'removed':
        deactivate(q);
        break;
      default:
        break;
    }
  });
  for (const q of allQueries()) if (q.getObserversCount() > 0) activate(q);

  // ---- helpers over the cache -------------------------------------------------------------
  const queriesWhere = (pred: (q: Query, k: ParsedQueryKey | undefined) => boolean): Query[] =>
    allQueries().filter((q) => pred(q, parseQueryKey(q.queryKey)));

  /** Invalidates (marks stale, refetches active ones). A fetching query always gets an action. */
  const invalidate = (
    pred: (q: Query, k: ParsedQueryKey | undefined) => boolean,
    refetchType?: 'none',
  ): void => {
    const hit = queriesWhere(pred);
    if (hit.length === 0) return;
    const hitSet = new Set<Query>(hit);
    if (options.invalidate) {
      void options.invalidate({
        predicate: (q) => hitSet.has(q),
        ...(refetchType === undefined ? {} : { refetchType }),
      });
      return;
    }
    if (refetchType === 'none') {
      void queryClient.invalidateQueries({ predicate: (q) => hitSet.has(q), refetchType });
      return;
    }
    for (const q of hit) {
      // `invalidate` is a no-op on a query that is already invalidated; force the action while
      // a read is in flight so the app's read epoch advances (D26).
      if (q.state.fetchStatus === 'fetching' && q.state.isInvalidated)
        q.setState({ isInvalidated: false });
    }
    void queryClient.invalidateQueries(
      { predicate: (q) => hitSet.has(q) },
      { cancelRefetch: true },
    );
  };

  const topicsOfQuery = (q: Query): Topic[] => topicsFor(q.queryKey);

  /** Queries (in the cache, observed or not) mapped to any of the given effective topics. */
  const queriesForTopics = (topics: Topic[]): Query[] => {
    const set = new Set(topics);
    return cache
      .getAll()
      .filter((q) => topicsOfQuery(q).some((t) => set.has(effectiveTopic(t)) || set.has(t)));
  };

  /** The entity queries of a ref: copies of its row, and views of it other modules put together. */
  const isEntityOf =
    (ref: string) =>
    (_q: Query, k: ParsedQueryKey | undefined): boolean =>
      k?.kind === 'entity' && k.ref === ref;
  /**
   * The version of the row a query holds. Several queries can stand for one ref, so each answers
   * for itself; a view without a version (a contact as the Directory sees it) has none, and can
   * only be read again.
   */
  const versionOf = (q: Query): number | undefined => {
    const v = (q.state.data as { version?: unknown } | undefined)?.version;
    return typeof v === 'number' ? v : undefined;
  };

  // ---- list invalidation, debounced per collection ----------------------------------------
  /** What a frame changed, for the lists it refreshes: `fields` is `undefined` for "anything". */
  interface ListChange {
    fields: readonly string[] | undefined;
  }
  const listTimers = new Map<string, object | number>();
  const pendingLists = new Map<string, { all: boolean; fields: Set<string> }>();
  const isListOf =
    (collection: string) =>
    (_q: Query, k: ParsedQueryKey | undefined): boolean =>
      (k?.kind === 'list' && k.collection === collection) || collectionAuxOf(k) === collection;
  /** Whether the query provably does not depend on any of the changed fields. */
  const unaffected = (q: Query, fields: ReadonlySet<string>): boolean => {
    const deps = registry.listDependsOn?.(q.queryKey);
    return deps !== undefined && !deps.some((f) => fields.has(f));
  };
  const scheduleLists = (collection: string, change: ListChange = { fields: undefined }): void => {
    const isList = isListOf(collection);
    const pending = pendingLists.get(collection) ?? { all: false, fields: new Set<string>() };
    pendingLists.set(collection, pending);
    if (change.fields === undefined) pending.all = true;
    else for (const f of change.fields) pending.fields.add(f);
    const own = change.fields === undefined ? undefined : new Set(change.fields);
    // Mark stale at once so nothing serves them as fresh; only the refetch is debounced.
    invalidate((q, k) => isList(q, k) && (own === undefined || !unaffected(q, own)), 'none');
    if (listTimers.has(collection)) return;
    listTimers.set(
      collection,
      setTimer(() => {
        listTimers.delete(collection);
        const p = pendingLists.get(collection);
        pendingLists.delete(collection);
        invalidate(
          (q, k) => isList(q, k) && (p === undefined || p.all || !unaffected(q, p.fields)),
        );
      }, LIST_DEBOUNCE_MS),
    );
  };

  // ---- change frames ----------------------------------------------------------------------
  const deferred = new Set<string>();

  const collectionOf = (ref: string, topics: Topic[]): { module?: string; collection?: string } => {
    const spec = registry.entityFor(ref);
    if (spec) return spec;
    for (const t of topics) {
      const p = parseTopic(t);
      if (p?.type === 'collection') return { collection: p.name };
    }
    return {};
  };

  const dropRefFromLists = (ref: string, collection: string | undefined): void => {
    if (collection === undefined) return;
    for (const q of queriesWhere((_q, k) => k?.kind === 'list' && k.collection === collection)) {
      queryClient.setQueryData(q.queryKey, (old: unknown) => removeRow(old, ref));
    }
  };

  const removeEntityKey = (ref: string): void => {
    for (const q of queriesWhere(isEntityOf(ref))) {
      if (q.getObserversCount() > 0)
        void queryClient.resetQueries({ queryKey: q.queryKey, exact: true });
      else cache.remove(q);
    }
  };

  const onChange = (frame: ChangeFrame, topics: Topic[]): void => {
    const linkTopics = topics.filter((t) => t.startsWith('links:'));
    if (isLinkEvent(frame.event_type) || linkTopics.length === topics.length) {
      for (const t of linkTopics) {
        const ref = t.slice('links:'.length);
        invalidate(
          (q) => JSON.stringify(q.queryKey) === JSON.stringify(auxKey('shell', 'links', ref)),
        );
      }
      return;
    }
    const ref = frame.ref;
    const isEntity = isEntityOf(ref);
    /** What the row does not fit: a view of the ref, and a query that is still loading. */
    const hasNoVersion = (q: Query, k: ParsedQueryKey | undefined): boolean =>
      isEntity(q, k) && versionOf(q) === undefined;
    if (frame.client_key !== undefined && options.pending?.isPendingOrRecent(frame.client_key)) {
      // The write put its result into the copies of the row, and only there.
      invalidate(hasNoVersion);
      return;
    }
    if (options.pending?.hasPending(ref)) {
      deferred.add(ref);
      options.onDeferred?.(ref);
      return;
    }
    const { module, collection } = collectionOf(ref, topics);

    if (frame.op === 'deleted' || frame.op === 'archived' || frame.op === 'merged') {
      options.evictEntity?.(ref);
      removeEntityKey(ref);
      dropRefFromLists(ref, collection);
      if (collection !== undefined) scheduleLists(collection);
      return;
    }

    const isCurrent = (q: Query): boolean => {
      const v = versionOf(q);
      return frame.version !== undefined && v !== undefined && v >= frame.version;
    };
    if (
      frame.data === undefined ||
      frame.version === undefined ||
      queriesWhere(isEntity).some(isCurrent)
    ) {
      // Read again what does not have the change yet. A copy that is current skips only its own
      // update: the lists still need their refresh (a filtered list may lack this entity), plan
      // 4.2 rule 5 (M2).
      invalidate((q, k) => isEntity(q, k) && !isCurrent(q));
      if (collection !== undefined) scheduleLists(collection);
      return;
    }

    if (options.writeEntity) {
      if (module !== undefined && collection !== undefined)
        options.writeEntity(ref, frame.data, { module, collection, version: frame.version });
      else invalidate((q, k) => isEntity(q, k) && versionOf(q) !== undefined);
    } else {
      const entityQueries = queriesWhere(isEntity);
      if (entityQueries.length === 0 && module !== undefined) {
        queryClient.setQueryData([module, 'entity', ref], frame.data);
      }
      for (const q of entityQueries)
        if (versionOf(q) !== undefined) queryClient.setQueryData(q.queryKey, frame.data);
      if (collection !== undefined) {
        for (const q of queriesWhere(
          (_q, k) => k?.kind === 'list' && k.collection === collection,
        )) {
          queryClient.setQueryData(q.queryKey, (old: unknown) => replaceRow(old, ref, frame.data));
        }
      }
    }
    invalidate(hasNoVersion);
    if (collection !== undefined) {
      // PF-18: the row was replaced in every cached variant (inline data); only variants whose
      // answer depends on a changed field need the server. Create, restore, no data or no
      // field list: everything refetches.
      const precise =
        frame.op === 'updated' && frame.fields !== undefined && frame.fields.length > 0;
      scheduleLists(collection, { fields: precise ? frame.fields : undefined });
    }
  };

  // ---- notify -----------------------------------------------------------------------------
  const onNotify = (frame: NotifyFrame, topics: Topic[]): void => {
    for (const topic of topics) {
      const p = parseTopic(topic);
      if (p?.type === 'user') {
        if (frame.kind === 'identity.grant.changed') options.onGrantChanged?.();
        else if (
          frame.kind.startsWith('inbox.item.') ||
          frame.kind.startsWith('review.proposal.')
        ) {
          invalidate(
            (_q, k) =>
              k?.module === 'shell' &&
              ((k.kind === 'aux' && k.name === 'inbox') ||
                (k.kind === 'list' && k.collection === 'inbox') ||
                (frame.kind.startsWith('review.proposal.') &&
                  ((k.kind === 'list' && k.collection === 'proposals') ||
                    (k.kind === 'aux' && k.name === 'proposal')))),
          );
        }
      } else if (p?.type === 'activity') {
        const ref = p.ref;
        invalidate((_q, k) => {
          if (k?.module !== 'shell' || k.kind !== 'list') return false;
          if (k.collection === 'comments') {
            const subject = (k.params as { subject?: unknown } | undefined)?.subject;
            return ref !== undefined && subject === ref;
          }
          if (k.collection !== 'activity') return false;
          const r = (k.params as { ref?: unknown } | undefined)?.ref;
          return (typeof r === 'string' ? r : undefined) === ref;
        });
      }
    }
  };

  // ---- quarantine, resync, forbidden ------------------------------------------------------
  const quarantine = (selected: Query[]): void => {
    // A collection-scoped revocation (list queries selected) also covers every cached entity
    // query of that collection and every ref found in the rows of the selected lists (B1), so the
    // app can purge their ledger bases, pending writes and persisted copies.
    const listCollections = new Set<string>();
    const rowRefs = new Set<string>();
    for (const q of selected) {
      const k = parseQueryKey(q.queryKey);
      if (k?.kind !== 'list') continue;
      listCollections.add(k.collection);
      for (const r of listRows(q.state.data)) {
        const ref = rowRef(r);
        if (ref !== undefined) rowRefs.add(ref);
      }
    }
    const queries = [...selected];
    if (listCollections.size > 0) {
      const have = new Set(queries);
      for (const q of allQueries()) {
        const k = parseQueryKey(q.queryKey);
        if (k?.kind !== 'entity' || have.has(q)) continue;
        const c = registry.entityFor(k.ref)?.collection;
        if (c !== undefined && listCollections.has(c)) queries.push(q);
      }
    }
    const keys = queries.map((q) => q.queryKey);
    const parsed = queries.map((q) => parseQueryKey(q.queryKey));
    const refs = [
      ...new Set([...parsed.flatMap((k) => (k?.kind === 'entity' ? [k.ref] : [])), ...rowRefs]),
    ];
    options.quarantine?.({ keys, refs });
    const collections = new Set<string>();
    for (const k of parsed) {
      if (k?.kind === 'list') collections.add(k.collection);
      if (k?.kind === 'entity') {
        const c = registry.entityFor(k.ref)?.collection;
        if (c !== undefined) collections.add(c);
      }
    }
    for (const c of collections) for (const ref of refs) dropRefFromLists(ref, c);
    // Cancel every in-flight read of the affected collections, not only the affected queries.
    void queryClient.cancelQueries({
      predicate: (q) => {
        const k = parseQueryKey(q.queryKey);
        if (k?.kind === 'list') return collections.has(k.collection);
        if (k?.kind === 'entity') {
          const c = registry.entityFor(k.ref)?.collection;
          return c !== undefined && collections.has(c);
        }
        return false;
      },
    });
    for (const q of queries) {
      if (q.getObserversCount() > 0)
        void queryClient.resetQueries({ queryKey: q.queryKey, exact: true });
      else cache.remove(q);
    }
  };

  const onResync = (frame: ResyncFrame, topics: Topic[]): void => {
    const affected = frame.subs === undefined ? allQueries() : queriesForTopics(topics);
    const keys = affected.map((q) => q.queryKey);
    if (frame.reason === 'acl_changed') quarantine(affected);
    else {
      const affectedSet = new Set<Query>(affected);
      invalidate((q) => affectedSet.has(q));
    }
    options.onResync?.(keys);
  };

  const onError = (frame: ErrorFrame, topics: Topic[]): void => {
    if (frame.code !== 'forbidden' || topics.length === 0) return;
    quarantine(queriesForTopics(topics));
  };

  // ---- coverage (D26, D12a) ---------------------------------------------------------------
  const onCovered = ({ topics, replayed }: { topics: Topic[]; replayed: boolean }): void => {
    // A welcome that answers a resumed hello replays everything since the resume point.
    if (replayed) return;
    const at = now();
    const mapped = new Set(queriesForTopics(topics));
    invalidate(
      (q) => mapped.has(q) && (q.state.dataUpdatedAt <= at || q.state.fetchStatus === 'fetching'),
    );
  };

  // ---- fallback polling -------------------------------------------------------------------
  let pollTimer: object | number | undefined;
  const stopPolling = (): void => {
    if (pollTimer !== undefined) clearTimer(pollTimer);
    pollTimer = undefined;
  };
  const poll = (): void => {
    pollTimer = setTimer(() => {
      invalidate(
        (q, k) =>
          (k?.kind === 'entity' ||
            k?.kind === 'list' ||
            (k?.kind === 'aux' && k.module === 'shell' && k.name === 'proposal')) &&
          q.getObserversCount() > 0 &&
          topicsFor(q.queryKey).length > 0,
      );
      poll();
    }, FALLBACK_POLL_MS);
  };
  const onState = (): void => {
    if (client.getState().status === 'fallback') {
      if (pollTimer === undefined) poll();
    } else stopPolling();
  };

  let welcomes = 0;
  const offs = [
    client.onFrame('change', onChange),
    client.onFrame('notify', onNotify),
    client.onFrame('resync', onResync),
    client.onFrame('error', onError),
    client.onCovered(onCovered),
    client.onState(onState),
    client.onFrame('welcome', () => {
      welcomes += 1;
      if (welcomes === 1) return;
      // notify frames are never replayed: refetch what only they invalidate
      invalidate((q) =>
        topicsFor(q.queryKey).some((t) => {
          const p = parseTopic(t);
          return p?.type === 'user' || p?.type === 'activity';
        }),
      );
    }),
  ];
  onState();

  return {
    detach: () => {
      for (const off of offs) off();
      unsubscribeCache();
      stopPolling();
      for (const t of listTimers.values()) clearTimer(t);
      listTimers.clear();
      for (const q of [...activeQueries.keys()]) deactivate(q);
      for (const release of effective.values()) release();
      effective.clear();
      wanted.clear();
    },
    holdTopicsFor: (queryKeys) => want(queryKeys.flatMap((k) => topicsFor(k))),
    settled: (ref) => {
      if (!deferred.delete(ref)) return;
      invalidate(isEntityOf(ref));
      const c = registry.entityFor(ref)?.collection;
      if (c !== undefined) scheduleLists(c);
    },
  };
}
