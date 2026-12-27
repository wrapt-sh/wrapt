import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { getDataLayer } from '@/data/current';
import type { DataLayer } from '@/data/layer';
import { notify as defaultNotify, type Notification } from '@/data/notify';
import { registerClearHook } from '@/data/session';
import { guardedMutationFn } from '@/data/write-guard';
import {
  batchUpdate,
  invalidateInbox,
  type ForwardAction,
  type BatchBody,
  type BatchResult,
} from './api';
import { itemCount, targetsFor, type InboxRow } from './rows';
import { checkCap, doneBlocked } from './selection';
import type { SeenTracker } from './seen';
import { formatSnoozeTime } from './snooze';

export interface InboxOverlay {
  action: ForwardAction;
  /** Hide only in open tabs; Done and Snoozed keep individual row identities. */
  hidden: boolean;
  seen_at?: string | null;
}
export interface InboxOverlayStore {
  getSnapshot(): ReadonlyMap<string, InboxOverlay>;
  subscribe(listener: () => void): () => void;
}
export interface InboxForwardWrite {
  action: ForwardAction;
  rows: readonly InboxRow[];
  until?: Date | string;
  timeZone?: string;
  idempotencyKey: string;
}
export interface InboxInverseWrite {
  action: 'reopen' | 'unsnooze';
  items: readonly NonNullable<BatchBody['items']>[number][];
  /** Queue locks only; inverse requests name concrete items, never group_keys. */
  groupKeys?: readonly string[];
  idempotencyKey: string;
}
export type InboxWrite = InboxForwardWrite | InboxInverseWrite;
export interface InboxWrites {
  runWrite(write: InboxWrite): Promise<boolean>;
  overlays: InboxOverlayStore;
  registerSeen(seen: Pick<SeenTracker, 'suppress'>): () => void;
  /** Ends the session's writes; a view must only unregister its seen tracker. */
  dispose(): void;
}

const sharedWrites = new WeakMap<PlatformApi, WeakMap<DataLayer, InboxWrites>>();

/** Accepted writes, locks and overlays live until sign-out, across every Inbox view. */
export function getInboxWrites(api: PlatformApi, layer = getDataLayer()): InboxWrites {
  let byLayer = sharedWrites.get(api);
  if (!byLayer) {
    byLayer = new WeakMap();
    sharedWrites.set(api, byLayer);
  }
  const existing = byLayer.get(layer);
  if (existing) return existing;
  const writes = createInboxWrites({ api, layer });
  byLayer.set(layer, writes);
  const offClear = registerClearHook(() => {
    writes.dispose();
    byLayer.delete(layer);
    offClear();
  });
  return writes;
}

/** Creates the queue; mounted views register only their own dwell trackers. */
export function createInboxWrites({
  api,
  seen,
  layer = getDataLayer(),
  notify = defaultNotify,
}: {
  api: PlatformApi;
  seen?: Pick<SeenTracker, 'suppress'>;
  layer?: DataLayer;
  notify?: (toast: Notification) => void;
}): InboxWrites {
  const tails = new Map<string, Promise<boolean>>();
  const entries = new Map<number, { keys: string[]; overlay: InboxOverlay }>();
  const listeners = new Set<() => void>();
  const seenTrackers = new Set(seen ? [seen] : []);
  const unreadAfter = new Map<string, number>();
  let snapshot: ReadonlyMap<string, InboxOverlay> = new Map(),
    generation = layer.generation.current(),
    sequence = 0,
    latestUndo = 0,
    disposed = false;
  let timer: ReturnType<typeof setTimeout> | undefined;
  function publish(): void {
    snapshot = new Map(
      [...entries.values()].flatMap((entry) =>
        entry.keys.map((key) => [key, entry.overlay] as const),
      ),
    );
    for (const listener of [...listeners]) listener();
    if (entries.size === 0 && timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
  }
  function checkGeneration(): void {
    if (generation !== layer.generation.current()) {
      generation = layer.generation.current();
      entries.clear();
      unreadAfter.clear();
      publish();
    }
  }
  // Generation has no subscribe API. Cache events cover quarantines; the short-lived monitor also
  // covers a bare advance while a request is held. getSnapshot checks synchronously before any render.
  function monitor(): void {
    if (timer !== undefined || entries.size === 0 || disposed) return;
    timer = setTimeout(() => {
      timer = undefined;
      checkGeneration();
      monitor();
    }, 16);
  }
  const offCache = layer.queryClient.getQueryCache().subscribe(checkGeneration);
  function remove(token: number): void {
    if (entries.delete(token)) publish();
  }
  const overlays: InboxOverlayStore = {
    getSnapshot() {
      checkGeneration();
      return snapshot;
    },
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };

  function offerUndo(
    write: InboxForwardWrite,
    response: BatchResult,
    rows: readonly InboxRow[],
    isCurrent: () => boolean,
  ): void {
    const count = response.changed.length || itemCount(rows);
    const title =
      write.action === 'done'
        ? count === 1
          ? 'Done'
          : `Marked ${String(count)} done`
        : `Snoozed${count === 1 ? '' : ` ${String(count)}`} until ${formatSnoozeTime(required(write.until), write.timeZone)}`;
    const versionById = new Map(response.items.map((item) => [item.id, item.version]));
    const items = response.changed.map((id) => ({
      id,
      expected_version: required(versionById.get(id)),
    }));
    const undoToken = ++latestUndo;
    let used = false;
    notify({
      key: 'inbox.undo',
      title,
      ...(items.length
        ? {
            action: {
              label: 'Undo',
              onClick: () => {
                if (used || undoToken !== latestUndo || !isCurrent()) return;
                used = true;
                void runWrite({
                  action: write.action === 'done' ? 'reopen' : 'unsnooze',
                  items,
                  groupKeys: [
                    ...new Set(
                      rows.flatMap((row) => (row.item.group_key ? [row.item.group_key] : [])),
                    ),
                  ],
                  idempotencyKey: newIdempotencyKey(),
                });
              },
            },
          }
        : {}),
    });
  }

  function runWrite(write: InboxWrite): Promise<boolean> {
    if (disposed) return Promise.resolve(false);
    checkGeneration();
    const token = ++sequence,
      sentGeneration = generation;
    const inverse = 'items' in write;
    const rows =
      'rows' in write ? [...new Map(write.rows.map((row) => [row.key, row])).values()] : [];
    if (write.action === 'unread')
      for (const row of rows) {
        for (const tracker of seenTrackers) tracker.suppress(row.item.id);
        unreadAfter.set(row.item.id, token);
      }
    const cap = checkCap(rows),
      blocked = write.action === 'done' ? doneBlocked(rows) : undefined;
    if (!cap.ok || blocked) {
      notify({ title: !cap.ok ? cap.message : required(blocked) });
      return Promise.resolve(false);
    }
    if (inverse ? write.items.length === 0 : rows.length === 0) return Promise.resolve(true);
    // Even an individual snoozed member locks its group: a queued group action can expand to it.
    const locks = [
      ...new Set(
        inverse
          ? [
              ...write.items.map((item) => `i:${item.id}`),
              ...(write.groupKeys ?? []).map((key) => `g:${key}`),
            ]
          : rows.flatMap((row) => [
              `i:${row.item.id}`,
              ...(row.item.group_key ? [`g:${row.item.group_key}`] : []),
            ]),
      ),
    ];
    const waits = [
      ...new Set(
        locks.flatMap((key) => {
          const tail = tails.get(key);
          return tail ? [tail] : [];
        }),
      ),
    ];
    const isCurrent = () => !disposed && sentGeneration === layer.generation.current();
    const execute = async (): Promise<boolean> => {
      checkGeneration();
      if (disposed || sentGeneration !== generation) return false;
      const effective =
        write.action === 'seen'
          ? rows.filter((row) => (unreadAfter.get(row.item.id) ?? 0) < token)
          : rows;
      if (!inverse && effective.length === 0) return true;
      // Undo waits for the server's refetch; only forward writes have optimistic overlays.
      if (!inverse) {
        const overlay: InboxOverlay = {
          action: write.action,
          hidden: write.action === 'done' || write.action === 'snooze',
          ...(write.action === 'seen'
            ? { seen_at: new Date().toISOString() }
            : write.action === 'unread'
              ? { seen_at: null }
              : {}),
        };
        entries.set(token, { keys: effective.map((r) => r.key), overlay });
        publish();
        monitor();
      }
      const body: BatchBody = inverse
        ? {
            action: write.action,
            items: [...write.items],
          }
        : {
            ...targetsFor(effective),
            action: write.action,
            ...(write.until === undefined
              ? {}
              : {
                  until: typeof write.until === 'string' ? write.until : write.until.toISOString(),
                }),
          };
      try {
        const response = await guardedMutationFn(() =>
          batchUpdate(api, body, write.idempotencyKey),
        )(undefined);
        checkGeneration();
        if (isCurrent()) {
          await invalidateInbox(layer);
          if (isCurrent() && !inverse && (write.action === 'done' || write.action === 'snooze'))
            offerUndo(write, response, effective, isCurrent);
        }
        return true;
      } catch (error) {
        checkGeneration();
        if (isCurrent()) {
          const retry = {
            label: 'Retry',
            onClick: () => {
              if (isCurrent()) void runWrite(write);
            },
          };
          if (inverse) {
            const failure = toApiError(error);
            if (failure.status === 412) {
              notify({
                title: `Couldn't undo: ${write.items.length === 1 ? 'it' : 'they'} changed in the meantime`,
              });
              await invalidateInbox(layer);
            } else {
              notify({
                title: "Couldn't undo",
                description: failure.message,
                ...(failure.retryable ? { action: retry } : {}),
              });
            }
            return false;
          }
          const count = String(itemCount(effective));
          const title =
            write.action === 'done'
              ? `Could not mark ${count} done`
              : write.action === 'snooze'
                ? `Could not snooze ${count}`
                : `Could not mark ${count} ${write.action === 'seen' ? 'read' : 'unread'}`;
          notify({
            title,
            description: error instanceof Error ? error.message : 'Please try again',
            action: retry,
          });
        }
        return false;
      } finally {
        remove(token);
      }
    };
    const result = waits.length ? Promise.all(waits).then(execute) : execute();
    for (const key of locks) tails.set(key, result);
    void result.finally(() => {
      for (const key of locks) if (tails.get(key) === result) tails.delete(key);
    });
    return result;
  }
  return {
    runWrite,
    overlays,
    registerSeen(tracker) {
      seenTrackers.add(tracker);
      return () => {
        seenTrackers.delete(tracker);
      };
    },
    dispose() {
      disposed = true;
      offCache();
      if (timer !== undefined) clearTimeout(timer);
      timer = undefined;
      entries.clear();
      publish();
      listeners.clear();
      unreadAfter.clear();
      seenTrackers.clear();
    },
  };
}

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
