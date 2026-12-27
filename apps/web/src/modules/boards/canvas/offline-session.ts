import { useCallback, useSyncExternalStore } from 'react';
import * as Y from 'yjs';
import { defaultOfflineStore, type OfflineStore } from './offline-store';

/*
 * One board's use of the offline store (BD7b decision 4). The log keeps every update the board's
 * document emits, whatever its origin: the server's state and this person's edits. Opening reads
 * the log, merges it into one baseline that `createBoardSession` applies to the document before
 * the provider's join, so the provider's own answer to the server's SyncStep1 carries and
 * acknowledges everything the server lacks. Nothing here replays or deletes because of "saved".
 */

/** Longest wait for the stored document before the board opens without it. */
export const BASELINE_TIMEOUT_MS = 1500;
/** Updates are appended at most this often (trailing), and when the page hides or the board closes. */
export const APPEND_DEBOUNCE_MS = 100;
const COMPACT_AFTER_MS = 24 * 60 * 60 * 1000;

export interface OfflineOptions {
  /** The store (default: the tab's IndexedDB store). */
  store?: OfflineStore;
  /** A guest's boards are never persisted. */
  guest: boolean;
  userId: string;
  now?: () => number;
  baselineTimeoutMs?: number;
  debounceMs?: number;
}

export interface OfflineBoard {
  readonly board: string;
  /** The stored document, or null when there is none, it could not be read in time or it is corrupt. */
  readonly baseline: Promise<Uint8Array | null>;
  /**
   * Deletes what the device holds for this board while the handle keeps working: its next writes
   * come after the deletion. Used when the stored document may hold edits that were never sent
   * and this person can no longer send them (a read-only role).
   */
  forgetStored(): void;
  /** Starts appending the document's updates; call after the baseline has been applied. */
  attach(doc: Y.Doc): void;
  /** Whether the device holds this board's changes now: the store is available, the last write succeeded and no batch is waiting to be re-appended. */
  kept(): boolean;
  subscribe(listener: () => void): () => void;
  /** Appends what is pending, then stops. Safe to call twice. */
  close(): Promise<void>;
  /** Drops what is pending and stops without writing (used by `discardOfflineBoard`). */
  abandon(): void;
}

const handles = new Map<string, Set<OfflineBoard>>();
const discards = new Map<string, Promise<void>>();
let sessionCounter = 0;

function newSessionId(): string {
  sessionCounter += 1;
  const random =
    typeof crypto !== 'undefined' && 'randomUUID' in crypto
      ? crypto.randomUUID()
      : String(Math.random()).slice(2);
  return `${random}-${String(sessionCounter)}`;
}

/** Merges stored records into one document update; null when nothing usable is stored. */
function mergeRecords(records: readonly { bytes: Uint8Array }[]): Uint8Array | null {
  if (records.length === 0) return null;
  const doc = new Y.Doc();
  try {
    for (const record of records) Y.applyUpdate(doc, record.bytes);
    return Y.encodeStateAsUpdate(doc);
  } catch {
    return null;
  } finally {
    doc.destroy();
  }
}

/**
 * Opens the offline handle of a board, or null when nothing may be stored: a guest, a missing
 * user, or a store that is unavailable (no IndexedDB, a failed open).
 */
export function openOfflineBoard(board: string, options: OfflineOptions): OfflineBoard | null {
  const store = options.store ?? defaultOfflineStore();
  if (options.guest || options.userId === '' || store.closed || !store.status().available) {
    return null;
  }
  const user = options.userId;
  const now = options.now ?? Date.now;
  const session = newSessionId();
  const debounceMs = options.debounceMs ?? APPEND_DEBOUNCE_MS;
  let closed = false;
  let pending: Uint8Array[] = [];
  /** A batch was not stored and is waiting to be appended again. */
  let failed = false;
  /** A deletion requested by `forgetStored` that later writes wait for. */
  let forgetting: Promise<void> | null = null;
  /** This board's edits are on the device: stored once, and nothing is waiting or in flight. */
  let persisted = false;
  let inFlight = 0;
  const listeners = new Set<() => void>();
  const notifyAll = (): void => {
    for (const listener of [...listeners]) listener();
  };
  const setFailed = (next: boolean): void => {
    if (failed === next) return;
    failed = next;
    notifyAll();
  };
  let timer: ReturnType<typeof setTimeout> | null = null;
  let detach: (() => void) | null = null;

  const load = async (): Promise<Uint8Array | null> => {
    // A discard of this board that is still deleting must finish before the replacement reads.
    await discards.get(board);
    const records = await store.readBoard(board, user);
    const merged = mergeRecords(records);
    if (merged === null) return null;
    // What the device already holds for this board counts as kept until an edit is waiting.
    persisted = true;
    notifyAll();
    const oldest = Math.min(...records.map((r) => r.at));
    if (!closed && (records.length > 1 || now() - oldest > COMPACT_AFTER_MS)) {
      // The new record refreshes the age too: only the keys read are deleted.
      void store.replaceBoard(
        board,
        user,
        session,
        records.map((r) => r.key),
        merged,
        now(),
      );
    }
    return merged;
  };

  const baseline = new Promise<Uint8Array | null>((resolve) => {
    const cap = setTimeout(() => {
      resolve(null);
    }, options.baselineTimeoutMs ?? BASELINE_TIMEOUT_MS);
    void load().then(
      (value) => {
        clearTimeout(cap);
        resolve(closed ? null : value);
      },
      () => {
        clearTimeout(cap);
        resolve(null);
      },
    );
  });

  const write = (): Promise<void> => {
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
    if (closed || pending.length === 0) return Promise.resolve();
    const batch = pending;
    const bytes = batch.length === 1 ? (batch[0] as Uint8Array) : Y.mergeUpdates(batch);
    pending = [];
    inFlight += 1;
    // Later updates depend on earlier ones: a batch that was not stored goes back in front of
    // whatever arrived meanwhile and is appended again with the next write.
    const append = (): Promise<boolean> => store.append(board, user, session, bytes, now());
    // A rejected append counts as a batch that was not stored, so inFlight always comes back down.
    const run = forgetting === null ? append() : forgetting.then(append);
    return run
      .catch(() => false)
      .then((stored) => {
        inFlight -= 1;
        if (stored) persisted = true;
        if (!stored && !closed) {
          pending = [bytes, ...pending];
          setFailed(true);
        } else if (stored && pending.length === 0) {
          setFailed(false);
        }
        notifyAll();
      });
  };
  const onPageHide = (): void => {
    void write();
  };

  const handle: OfflineBoard = {
    board,
    baseline,
    attach(doc) {
      if (closed || detach !== null) return;
      const onUpdate = (update: Uint8Array): void => {
        if (closed) return;
        pending.push(update);
        notifyAll();
        timer ??= setTimeout(() => {
          timer = null;
          void write();
        }, debounceMs);
      };
      doc.on('update', onUpdate);
      if (typeof window !== 'undefined') window.addEventListener('pagehide', onPageHide);
      detach = () => {
        doc.off('update', onUpdate);
        if (typeof window !== 'undefined') window.removeEventListener('pagehide', onPageHide);
      };
      // Prune old boards once per opening; failures are the store's to absorb.
      void store.trim(user, now());
    },
    forgetStored() {
      if (closed) return;
      persisted = false;
      notifyAll();
      const done = (forgetting ?? Promise.resolve())
        .then(() => store.deleteBoard(board))
        .finally(() => {
          if (forgetting === done) forgetting = null;
        });
      forgetting = done;
    },
    kept() {
      const status = store.status();
      return (
        !closed &&
        status.available &&
        status.lastWriteOk &&
        !failed &&
        persisted &&
        pending.length === 0 &&
        inFlight === 0
      );
    },
    subscribe(listener) {
      listeners.add(listener);
      const unsubscribe = store.subscribe(listener);
      return () => {
        listeners.delete(listener);
        unsubscribe();
      };
    },
    async close() {
      if (closed) return;
      const done = write();
      closed = true;
      detach?.();
      detach = null;
      handles.get(board)?.delete(handle);
      await done;
    },
    abandon() {
      closed = true;
      pending = [];
      if (timer !== null) clearTimeout(timer);
      timer = null;
      detach?.();
      detach = null;
      handles.get(board)?.delete(handle);
    },
  };
  let set = handles.get(board);
  if (!set) {
    set = new Set();
    handles.set(board, set);
  }
  set.add(handle);
  return handle;
}

/**
 * Forgets what the device holds for a board whose local state must not come back: the rebuild of
 * a rejected or refused session calls it first. Every open handle of the board stops writing
 * (pending writes are dropped and cannot recreate the records), then the records are deleted; a
 * replacement session's baseline load waits for that deletion.
 */
export function discardOfflineBoard(board: string, store?: OfflineStore): Promise<void> {
  const target = store ?? defaultOfflineStore();
  for (const handle of [...(handles.get(board) ?? [])]) handle.abandon();
  const done = target.deleteBoard(board).finally(() => {
    if (discards.get(board) === done) discards.delete(board);
  });
  discards.set(board, done);
  return done;
}

/** Whether this board's changes are kept on the device now (false without a handle). */
export function useOfflineKept(offline: OfflineBoard | null): boolean {
  const subscribe = useCallback(
    (listener: () => void) => (offline ? offline.subscribe(listener) : () => undefined),
    [offline],
  );
  const snapshot = useCallback(() => offline?.kept() === true, [offline]);
  return useSyncExternalStore(subscribe, snapshot, () => false);
}
