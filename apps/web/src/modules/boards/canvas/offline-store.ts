import { OFFLINE_DB, trackOfflineStore } from '../offline-db';

const asError = (error: unknown): Error =>
  error instanceof Error ? error : new Error(String(error));

/*
 * The boards offline store (ADR-0101 section 6 V1, BD7b decision 4): an append-only log of the
 * Yjs updates a board's document emits, in one IndexedDB database, with no dependency. The
 * store is a cache of the last known state plus unsent edits. It is trimmed only by age (30 days)
 * and by a cap of 20 boards per user; nothing is deleted because "saved" was reported.
 *
 * Every database call is wrapped: a failure sets `available` or `lastWriteOk` to false and is
 * never thrown into the board, which goes on working in memory.
 */

/** Records older than this since the board's last write are trimmed. */
export const MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000;
/** The most boards kept per user; the least recently written go first. */
export const MAX_BOARDS = 20;

/** One stored update (or a compacted state): `key` is its place in the log. */
export interface OfflineRecord {
  key: number;
  session: string;
  at: number;
  bytes: Uint8Array;
}

export interface OfflineStatus {
  /** False when IndexedDB is missing, blocked or failed to open. */
  available: boolean;
  /** False after a failed write until the next one succeeds. */
  lastWriteOk: boolean;
}

export interface OfflineStore {
  /** A stable snapshot: the same object until `available` or `lastWriteOk` changes. */
  status(): OfflineStatus;
  subscribe(listener: () => void): () => void;
  /** True after `close` or `deleteAll`: every operation then does nothing. */
  readonly closed: boolean;
  /** Resolves true only when the update is durably stored; false on any failure. */
  append(
    board: string,
    user: string,
    session: string,
    bytes: Uint8Array,
    at: number,
  ): Promise<boolean>;
  /** The board's records of this user, oldest first; empty on failure. */
  readBoard(board: string, user: string): Promise<OfflineRecord[]>;
  /**
   * Compaction: in one transaction deletes the records with `readKeys` and adds `merged` as one
   * record. A record appended after the read is not in `readKeys`, so it survives.
   */
  replaceBoard(
    board: string,
    user: string,
    session: string,
    readKeys: readonly number[],
    merged: Uint8Array,
    at: number,
  ): Promise<void>;
  deleteBoard(board: string): Promise<void>;
  /** Drops this user's boards untouched for 30 days and all but the 20 most recent. */
  trim(user: string, now: number): Promise<void>;
  /** Deletes the database and closes the store to writes (sign-out, 401, user change). */
  deleteAll(): Promise<void>;
  /** Closes the connection; later operations do nothing. */
  close(): void;
}

/** What differs between IndexedDB and the in-memory fake; `createOfflineStore` adds the rest. */
export interface OfflineBackend {
  /** Opens (lazily, once); rejects when the database cannot be opened. */
  ready(): Promise<void>;
  add(row: Row): Promise<void>;
  read(board: string, user: string): Promise<OfflineRecord[]>;
  replace(board: string, readKeys: readonly number[], row: Row): Promise<void>;
  deleteBoards(boards: readonly string[]): Promise<void>;
  /** The user's boards with the time of their latest record. */
  boards(user: string): Promise<{ board: string; last: number }[]>;
  /** Closes the connection and deletes the database. */
  destroy(): Promise<void>;
  close(): void;
}

export interface Row {
  board: string;
  user: string;
  session: string;
  at: number;
  bytes: Uint8Array;
}

export function createOfflineStore(
  backend: OfflineBackend,
  initial: { available?: boolean } = {},
): OfflineStore {
  let closed = false;
  let status: OfflineStatus = { available: initial.available ?? true, lastWriteOk: true };
  const listeners = new Set<() => void>();
  const set = (next: Partial<OfflineStatus>): void => {
    if (
      (next.available === undefined || next.available === status.available) &&
      (next.lastWriteOk === undefined || next.lastWriteOk === status.lastWriteOk)
    ) {
      return;
    }
    status = { ...status, ...next };
    for (const listener of [...listeners]) listener();
  };

  const isClosed = (): boolean => closed;

  /** Runs `op` unless the store is closed; a failure becomes the fallback, never an exception. */
  const guarded = async <T>(fallback: T, write: boolean, op: () => Promise<T>): Promise<T> => {
    if (closed || !status.available) return fallback;
    try {
      await backend.ready();
    } catch {
      set({ available: false, lastWriteOk: false });
      return fallback;
    }
    if (isClosed()) return fallback;
    try {
      const result = await op();
      if (write) set({ lastWriteOk: true });
      return result;
    } catch {
      if (write) set({ lastWriteOk: false });
      else set({ available: false });
      return fallback;
    }
  };

  const untrack = trackOfflineStore(() => store.deleteAll());
  const store: OfflineStore = {
    status: () => status,
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    get closed() {
      return closed;
    },
    append: (board, user, session, bytes, at) =>
      guarded(false, true, async () => {
        await backend.add({ board, user, session, at, bytes });
        return true;
      }),
    readBoard: (board, user) =>
      guarded<OfflineRecord[]>([], false, () => backend.read(board, user)),
    replaceBoard: (board, user, session, readKeys, merged, at) =>
      guarded(undefined, true, () =>
        backend.replace(board, readKeys, { board, user, session, at, bytes: merged }),
      ),
    deleteBoard: (board) => guarded(undefined, true, () => backend.deleteBoards([board])),
    trim: (user, now) =>
      guarded(undefined, false, async () => {
        const boards = await backend.boards(user);
        const fresh = boards
          .filter((b) => now - b.last <= MAX_AGE_MS)
          .sort((a, b) => b.last - a.last);
        const keep = new Set(fresh.slice(0, MAX_BOARDS).map((b) => b.board));
        const drop = boards.filter((b) => !keep.has(b.board)).map((b) => b.board);
        if (drop.length > 0) await backend.deleteBoards(drop);
      }),
    async deleteAll() {
      if (closed) return;
      closed = true;
      untrack();
      try {
        await backend.destroy();
      } catch {
        // Nothing more to remove.
      }
    },
    close() {
      if (closed) return;
      closed = true;
      untrack();
      try {
        backend.close();
      } catch {
        // Already closed.
      }
    },
  };
  return store;
}

// --- in-memory fake (tests, stories, and the store when IndexedDB is absent) --------------------

export interface FakeBackend extends OfflineBackend {
  /** Every row now stored, in key order. */
  dump(): (Row & { key: number })[];
  /** Makes the next `count` writes (add or replace) fail, for the failed-write tests. */
  failWrites(count: number): void;
  /** Makes `ready` reject, like `indexedDB.open` throwing. */
  failOpen(): void;
  readonly destroyed: boolean;
}

export function createFakeBackend(): FakeBackend {
  const rows = new Map<number, Row>();
  let next = 1;
  let failing = 0;
  let openFails = false;
  let destroyed = false;
  const maybeFail = (): void => {
    if (failing > 0) {
      failing -= 1;
      throw new Error('QuotaExceededError');
    }
  };
  return {
    get destroyed() {
      return destroyed;
    },
    failWrites(count) {
      failing = count;
    },
    failOpen() {
      openFails = true;
    },
    dump: () => [...rows].map(([key, row]) => ({ ...row, key })),
    ready: () => (openFails ? Promise.reject(new Error('SecurityError')) : Promise.resolve()),
    add(row) {
      try {
        maybeFail();
      } catch (error) {
        return Promise.reject(asError(error));
      }
      rows.set(next++, { ...row, bytes: row.bytes.slice() });
      return Promise.resolve();
    },
    read(board, user) {
      const found: OfflineRecord[] = [];
      for (const [key, row] of rows) {
        if (row.board === board && row.user === user) {
          found.push({ key, session: row.session, at: row.at, bytes: row.bytes.slice() });
        }
      }
      return Promise.resolve(found);
    },
    replace(_board, readKeys, row) {
      try {
        maybeFail();
      } catch (error) {
        return Promise.reject(asError(error));
      }
      for (const key of readKeys) rows.delete(key);
      rows.set(next++, { ...row, bytes: row.bytes.slice() });
      return Promise.resolve();
    },
    deleteBoards(boards) {
      for (const [key, row] of [...rows]) if (boards.includes(row.board)) rows.delete(key);
      return Promise.resolve();
    },
    boards(user) {
      const latest = new Map<string, number>();
      for (const row of rows.values()) {
        if (row.user === user) latest.set(row.board, Math.max(latest.get(row.board) ?? 0, row.at));
      }
      return Promise.resolve([...latest].map(([board, last]) => ({ board, last })));
    },
    destroy() {
      destroyed = true;
      rows.clear();
      return Promise.resolve();
    },
    close() {
      // Nothing to release.
    },
  };
}

/** A store over the in-memory fake, for tests and the mock app (`backend` to inspect it). */
export function createFakeOfflineStore(): { store: OfflineStore; backend: FakeBackend } {
  const backend = createFakeBackend();
  return { store: createOfflineStore(backend), backend };
}

// --- IndexedDB -----------------------------------------------------------------------------------

const OBJECTS = 'updates';

function requestResult<T>(request: IDBRequest<T>): Promise<T> {
  return new Promise((resolve, reject) => {
    request.onsuccess = () => {
      resolve(request.result);
    };
    request.onerror = () => {
      reject(request.error ?? new Error('IndexedDB request failed'));
    };
  });
}

/** The IndexedDB backend: one database, one object store with the `board` and `user` indexes. */
export function createIdbBackend(name: string = OFFLINE_DB): OfflineBackend {
  let opening: Promise<IDBDatabase> | null = null;
  let db: IDBDatabase | null = null;

  const open = (): Promise<IDBDatabase> => {
    opening ??= new Promise<IDBDatabase>((resolve, reject) => {
      try {
        const request = indexedDB.open(name, 1);
        request.onupgradeneeded = () => {
          const created = request.result.createObjectStore(OBJECTS, {
            keyPath: 'key',
            autoIncrement: true,
          });
          created.createIndex('board', 'board');
          created.createIndex('user', 'user');
        };
        request.onsuccess = () => {
          db = request.result;
          // Another tab deleting or upgrading the database (sign-out) must not be blocked by us.
          db.onversionchange = () => {
            db?.close();
            db = null;
            opening = null;
          };
          resolve(db);
        };
        request.onerror = () => {
          reject(request.error ?? new Error('IndexedDB open failed'));
        };
        request.onblocked = () => {
          reject(new Error('IndexedDB open blocked'));
        };
      } catch (error) {
        reject(asError(error));
      }
    });
    // A failed open may be retried by the next operation only if the store allows it; the store
    // marks itself unavailable, so keep the rejection.
    return opening;
  };

  /** One transaction; resolves when it has committed. */
  const run = async <T>(
    mode: IDBTransactionMode,
    work: (objects: IDBObjectStore) => Promise<T> | T,
  ): Promise<T> => {
    const database = await open();
    return new Promise<T>((resolve, reject) => {
      const tx = database.transaction(OBJECTS, mode);
      let result: T;
      tx.oncomplete = () => {
        resolve(result);
      };
      tx.onerror = () => {
        reject(tx.error ?? new Error('IndexedDB transaction failed'));
      };
      tx.onabort = () => {
        reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      };
      void Promise.resolve(work(tx.objectStore(OBJECTS))).then(
        (value) => {
          result = value;
        },
        (error: unknown) => {
          try {
            tx.abort();
          } catch {
            // Already finished.
          }
          reject(asError(error));
        },
      );
    });
  };

  return {
    ready: async () => {
      await open();
    },
    add: (row) =>
      run('readwrite', (objects) => {
        objects.add(row);
      }),
    read: (board, user) =>
      run('readonly', async (objects) => {
        const rows = (await requestResult(objects.index('board').getAll(board))) as (Row & {
          key: number;
        })[];
        return rows
          .filter((r) => r.user === user)
          .map((r) => ({ key: r.key, session: r.session, at: r.at, bytes: r.bytes }))
          .sort((a, b) => a.key - b.key);
      }),
    replace: (_board, readKeys, row) =>
      run('readwrite', (objects) => {
        for (const key of readKeys) objects.delete(key);
        objects.add(row);
      }),
    deleteBoards: (boards) =>
      run('readwrite', async (objects) => {
        const index = objects.index('board');
        for (const board of boards) {
          const keys = await requestResult(index.getAllKeys(board));
          for (const key of keys) objects.delete(key);
        }
      }),
    boards: (user) =>
      run(
        'readonly',
        (objects) =>
          new Promise<{ board: string; last: number }[]>((resolve, reject) => {
            const latest = new Map<string, number>();
            const request = objects.index('user').openCursor(user);
            request.onsuccess = () => {
              const cursor = request.result;
              if (cursor === null) {
                resolve([...latest].map(([board, last]) => ({ board, last })));
                return;
              }
              const row = cursor.value as Row;
              latest.set(row.board, Math.max(latest.get(row.board) ?? 0, row.at));
              cursor.continue();
            };
            request.onerror = () => {
              reject(request.error ?? new Error('IndexedDB cursor failed'));
            };
          }),
      ),
    destroy: async () => {
      // Release the connection so the delete is not blocked, then delete the database by name.
      db?.close();
      db = null;
      opening = null;
      await new Promise<void>((resolve) => {
        try {
          const request = indexedDB.deleteDatabase(name);
          request.onsuccess = () => {
            resolve();
          };
          request.onerror = () => {
            resolve();
          };
          request.onblocked = () => {
            setTimeout(resolve, 2000);
          };
        } catch {
          resolve();
        }
      });
    },
    close() {
      db?.close();
      db = null;
      opening = null;
    },
  };
}

/** A store over IndexedDB; `available` starts false when the browser has none. */
export function createIdbOfflineStore(name: string = OFFLINE_DB): OfflineStore {
  return createOfflineStore(createIdbBackend(name), {
    available: typeof indexedDB !== 'undefined',
  });
}

let current: OfflineStore | null = null;

/**
 * The tab's store, created on first use. After `deleteAll` (sign-out, a user change) the old one is
 * closed for good and the next call opens a fresh one.
 */
export function defaultOfflineStore(): OfflineStore {
  if (current === null || current.closed) current = createIdbOfflineStore();
  return current;
}
