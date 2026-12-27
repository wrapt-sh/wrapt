import { addItem, createItem, getItems, setGeometry } from '@wrapt/board-engine';
import { createCollabClient, type CollabClient } from '@wrapt/editor/provider';
import { createCollabTestServer, type CollabTestServer } from '@wrapt/editor/testing';
import { act, renderHook, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import * as Y from 'yjs';
import { wipeOfflineDatabase } from '../offline-db';
import { discardOfflineBoard, openOfflineBoard, useOfflineKept } from './offline-session';
import { createFakeOfflineStore, type FakeBackend, type OfflineStore } from './offline-store';
import { createBoardSession, type BoardSession } from './session';
import { useBoardSession, useRebuildingBoardSession } from './useBoardSession';

/*
 * The offline session against the collaboration test server and the in-memory store (BD7b C4):
 * the stored document is applied before the server speaks, edits made offline travel in the
 * join's SyncStep2 and are saved only when acknowledged, two tabs keep both edits, a discard
 * precedes a rebuild, sign-out empties the store, a guest is never persisted.
 */

const BOARD = '0198f0c0-3000-7000-8000-000000000011';
const maya = { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' };
const USER = 'user:seed';
const id = (name: string): string => name.padEnd(12, '_');

/** A socket that never opens: the server and the network are unreachable. */
class DeadSocket {
  binaryType = 'arraybuffer';
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;
  send(): void {
    // Nothing is sent.
  }
  close(): void {
    // Nothing to close.
  }
}

let server: CollabTestServer;
let store: OfflineStore;
let backend: FakeBackend;
const clients: CollabClient[] = [];
const sessions: BoardSession[] = [];

function seed(): void {
  server.seed(BOARD);
  const doc = server.doc(BOARD);
  const base = { by: USER, ts: 1_700_000_000_000 };
  addItem(
    doc,
    { ...base, id: id('A'), t: 'sticky', g: [100, 100, 150, 150, 0, null], z: 'a0', text: 'alpha' },
    'seed',
  );
  addItem(
    doc,
    { ...base, id: id('B'), t: 'sticky', g: [500, 100, 150, 150, 0, null], z: 'a1', text: 'beta' },
    'seed',
  );
}

function onlineClient(): CollabClient {
  const client = createCollabClient({
    url: 'ws://boards.example/api/v1/boards/collab',
    WebSocket: server.socketFactory(maya.id),
  });
  clients.push(client);
  return client;
}

function deadClient(): CollabClient {
  const client = createCollabClient({
    url: 'ws://boards.example/api/v1/boards/collab',
    WebSocket: DeadSocket,
  });
  clients.push(client);
  return client;
}

/** What `useBoardSession` does, as a function: wait for the baseline, then build the session. */
async function openSession(
  client: CollabClient,
  options: { writable?: boolean; guest?: boolean } = {},
): Promise<BoardSession> {
  const offline = openOfflineBoard(BOARD, {
    store,
    guest: options.guest ?? false,
    userId: maya.id,
    debounceMs: 5,
  });
  const baseline = offline ? await offline.baseline : null;
  const session = createBoardSession({
    docRef: BOARD,
    user: maya,
    client,
    baseline,
    baselineWritable: options.writable ?? true,
    offline,
  });
  sessions.push(session);
  return session;
}

/** Opens a dead-socket session over another store (one that fails in a way the fake cannot). */
async function openSessionWith(other: OfflineStore): Promise<BoardSession> {
  const offline = openOfflineBoard(BOARD, {
    store: other,
    guest: false,
    userId: maya.id,
    debounceMs: 5,
  });
  const session = createBoardSession({
    docRef: BOARD,
    user: maya,
    client: deadClient(),
    baseline: offline ? await offline.baseline : null,
    baselineWritable: true,
    offline,
  });
  sessions.push(session);
  return session;
}

async function until(condition: () => boolean, ms = 4000): Promise<void> {
  const end = Date.now() + ms;
  while (!condition()) {
    if (Date.now() > end) throw new Error('timed out waiting for the condition');
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
}

/** The board as the device holds it: every record of the log merged into one document. */
async function stored(): Promise<Y.Doc> {
  const doc = new Y.Doc();
  for (const record of await store.readBoard(BOARD, maya.id)) Y.applyUpdate(doc, record.bytes);
  return doc;
}

/** Closes a session cleanly: its pending changes reach the store first. */
async function leave(session: BoardSession): Promise<void> {
  await session.offline?.close();
  session.destroy();
}

beforeEach(() => {
  server = createCollabTestServer({ acks: 'auto', flushMs: 20 });
  seed();
  ({ store, backend } = createFakeOfflineStore());
});
afterEach(() => {
  for (const s of sessions.splice(0)) s.destroy();
  for (const c of clients.splice(0)) c.close();
  server.dispose();
});

describe('offline session', () => {
  it('stores the server state and shows it on reopening before any server frame', async () => {
    const first = await openSession(onlineClient());
    await until(() => first.provider.synced);
    await leave(first);

    // A writable one is applied before the first frame; the provider counts it as unsent.
    const editor = await openSession(deadClient());
    expect(editor.store.sortedItems()).toHaveLength(2);
    expect(editor.restored).toBe(true);
    expect(editor.provider.synced).toBe(false);
    expect(editor.provider.unpersisted).toBe(true);
    await leave(editor);

    // A read-only role never applies the stored document: it may hold unsent edits.
    const seen: number[] = [];
    const dead = deadClient();
    const spy = {
      ...dead,
      connector: (session: Parameters<CollabClient['connector']>[0]) => {
        seen.push(getItems(session.doc).size);
        return dead.connector(session);
      },
    } as CollabClient;
    const viewer = await openSession(spy, { writable: false });
    expect(seen).toEqual([0]);
    expect(viewer.store.sortedItems()).toHaveLength(0);
    expect(viewer.restored).toBe(false);
    expect(viewer.provider.synced).toBe(false);
  });

  it('a viewer reopening a board with unsent edits drops them, and a later promotion does not upload them', async () => {
    const first = await openSession(onlineClient());
    await until(() => first.provider.synced);
    await leave(first);

    // An editor edits offline, so the device holds an edit the server never saw.
    const offline = await openSession(deadClient());
    setGeometry(offline.doc, id('A'), [700, 700, 150, 150, 0, null]);
    await leave(offline);

    // The role is now read-only: the unsent edit is not shown, not kept, not saved.
    const viewer = await openSession(deadClient(), { writable: false });
    expect(viewer.store.sortedItems()).toHaveLength(0);
    await leave(viewer);
    expect(getItems(await stored()).size).toBe(0);

    // Promoted again: nothing from the dropped edit reaches the server.
    const editor = await openSession(onlineClient());
    await until(() => editor.provider.synced);
    expect((getItems(server.doc(BOARD)).get(id('A'))?.toJSON() as { g: number[] }).g[0]).toBe(100);
    expect((getItems(editor.doc).get(id('A'))?.toJSON() as { g: number[] }).g[0]).toBe(100);
  });

  it('sends an offline edit of a server-created item in the join and stays saving until acknowledged', async () => {
    server.dispose();
    server = createCollabTestServer({ acks: 'manual' });
    seed();
    const first = await openSession(onlineClient());
    await until(() => first.provider.synced);
    await leave(first);

    // Offline: edit item A, which the server created.
    const offline = await openSession(deadClient());
    setGeometry(offline.doc, id('A'), [700, 700, 150, 150, 0, null]);
    await leave(offline);

    // Back online: the answer to the server's SyncStep1 carries the edit.
    const again = await openSession(onlineClient());
    await until(
      () => (getItems(server.doc(BOARD)).get(id('A'))?.toJSON() as { g: number[] }).g[0] === 700,
    );
    expect(again.provider.unpersisted).toBe(true);
    expect(again.provider.saveState).toBe('saving');
    server.ack(BOARD, maya.id);
    await until(() => !again.provider.unpersisted);
    expect(again.provider.saveState).toBe('saved');
  });

  it('keeps both edits of two tabs on one board, one saved and one made offline', async () => {
    const first = await openSession(onlineClient());
    await until(() => first.provider.synced);
    // The second tab has no server: it opens from the device.
    const second = await openSession(deadClient());
    expect(second.store.sortedItems()).toHaveLength(2);

    createItem(first.store, 'sticky', { x: 0, y: 0, text: 'from the first tab' });
    setGeometry(second.doc, id('A'), [321, 100, 150, 150, 0, null]);
    await until(() => getItems(server.doc(BOARD)).size === 3);
    await first.offline?.close();
    await second.offline?.close();

    // The device holds the first tab's item and the second tab's move, in one log.
    const doc = await stored();
    expect(getItems(doc).size).toBe(3);
    expect((getItems(doc).get(id('A'))?.toJSON() as { g: number[] }).g[0]).toBe(321);
  });

  it('does not store for a guest or a missing user', async () => {
    expect(openOfflineBoard(BOARD, { store, guest: true, userId: maya.id })).toBeNull();
    expect(openOfflineBoard(BOARD, { store, guest: false, userId: '' })).toBeNull();
    const session = await openSession(onlineClient(), { guest: true });
    await until(() => session.provider.synced);
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'guest note' });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(backend.dump()).toEqual([]);
  });

  it('opens without the cache when the stored document does not arrive in time', async () => {
    const first = await openSession(onlineClient());
    await until(() => first.provider.synced);
    await leave(first);
    const slow: OfflineStore = { ...store, readBoard: () => new Promise(() => undefined) };
    const handle = openOfflineBoard(BOARD, {
      store: slow,
      guest: false,
      userId: maya.id,
      baselineTimeoutMs: 30,
    });
    expect(await handle?.baseline).toBeNull();
  });

  it('compacts what it read into one record on opening', async () => {
    const first = await openSession(onlineClient());
    await until(() => first.provider.synced);
    createItem(first.store, 'sticky', { x: 0, y: 0, text: 'one' });
    await new Promise((resolve) => setTimeout(resolve, 30));
    createItem(first.store, 'sticky', { x: 10, y: 0, text: 'two' });
    await new Promise((resolve) => setTimeout(resolve, 30));
    await leave(first);
    expect((await store.readBoard(BOARD, maya.id)).length).toBeGreaterThan(1);
    const again = await openSession(deadClient());
    await until(() => backend.dump().length === 1);
    expect(again.store.sortedItems()).toHaveLength(4);
    expect(getItems(await stored()).size).toBe(4);
  });
});

describe('discard before a rebuild', () => {
  it('a rejected session is replaced by one that loads no refused update, and a pending write cannot restore it', async () => {
    const client = onlineClient();
    const offline = { guest: false, writable: true, store, debounceMs: 20 };
    const { result } = renderHook(() =>
      useRebuildingBoardSession(BOARD, maya, { client: () => client, offline }),
    );
    await waitFor(() => {
      expect(result.current.session?.provider.synced).toBe(true);
    });
    const first = result.current.session;
    if (!first) throw new Error('no session');
    act(() => {
      createItem(first.store, 'sticky', { x: 0, y: 0, text: 'doomed' });
      server.setRole(BOARD, maya.id, 'viewer');
    });
    await waitFor(
      () => {
        expect(result.current.rejected).toBe(true);
        expect(result.current.session).not.toBe(first);
        expect(result.current.session?.provider.synced).toBe(true);
      },
      { timeout: 4000 },
    );
    const second = result.current.session;
    if (!second) throw new Error('no rebuilt session');
    // The replacement shows what the server holds, and the device never holds the refused item.
    expect(second.store.sortedItems()).toHaveLength(2);
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(getItems(await stored()).size).toBe(2);
    expect(backend.dump().length).toBeGreaterThan(0);
  });

  it('discardOfflineBoard closes open handles and deletes the board', async () => {
    const session = await openSession(deadClient());
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'pending' });
    await discardOfflineBoard(BOARD, store);
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(await store.readBoard(BOARD, maya.id)).toEqual([]);
    // The handle is closed for good: a later edit is not stored either.
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'later' });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(await store.readBoard(BOARD, maya.id)).toEqual([]);
  });
});

describe('sign-out', () => {
  it('the clear hook deletes the database, closes the store, and later writes are ignored', async () => {
    const session = await openSession(onlineClient());
    await until(() => session.provider.synced);
    await session.offline?.close();
    expect(backend.dump().length).toBeGreaterThan(0);
    await wipeOfflineDatabase();
    expect(store.closed).toBe(true);
    expect(backend.destroyed).toBe(true);
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'after sign-out' });
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(backend.dump()).toEqual([]);
  });
});

describe('the save indicator state', () => {
  it('says "on this device" only while the last write succeeded, and recovers after a good write', async () => {
    const session = await openSession(deadClient());
    const offline = session.offline;
    if (!offline) throw new Error('no offline handle');
    const { result } = renderHook(() => useOfflineKept(offline));
    // ADR-0101: nothing has been written for this board yet, so it is not "on this device".
    expect(result.current).toBe(false);
    createItem(session.store, 'sticky', { x: -5, y: -5, text: 'first write' });
    await waitFor(() => {
      expect(result.current).toBe(true);
    });
    backend.failWrites(1);
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'unlucky' });
    await waitFor(() => {
      expect(result.current).toBe(false);
    });
    // The leave guard follows the provider, not the store: the change is still unsent.
    expect(session.provider.unpersisted).toBe(true);
    createItem(session.store, 'sticky', { x: 5, y: 5, text: 'lucky' });
    await waitFor(() => {
      expect(result.current).toBe(true);
    });
  });

  it('keeps a failed batch and re-appends it with the next one, so reopening has both edits', async () => {
    const session = await openSession(deadClient());
    const offline = session.offline;
    if (!offline) throw new Error('no offline handle');
    backend.failWrites(1);
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'first edit' });
    // Not "kept" is also true before any write: wait until the failed write has happened.
    await waitFor(() => {
      expect(store.status().lastWriteOk).toBe(false);
    });
    expect(offline.kept()).toBe(false);
    createItem(session.store, 'sticky', { x: 5, y: 5, text: 'second edit' });
    await waitFor(() => {
      expect(offline.kept()).toBe(true);
    });
    await leave(session);

    const doc = await stored();
    // The board was empty on the device: both created items must be in the stored log.
    expect(getItems(doc).size).toBe(2);
  });

  it('tells subscribers when opening finds stored changes, and forgetting them resets it', async () => {
    const source = new Y.Doc();
    source.getMap('m').set('a', 1);
    await store.append(BOARD, maya.id, 'earlier', Y.encodeStateAsUpdate(source), Date.now());
    const offline = openOfflineBoard(BOARD, { store, guest: false, userId: maya.id });
    if (!offline) throw new Error('no offline handle');
    const { result } = renderHook(() => useOfflineKept(offline));
    expect(result.current).toBe(false);
    await offline.baseline;
    await waitFor(() => {
      expect(result.current).toBe(true);
    });
    offline.forgetStored();
    await waitFor(() => {
      expect(result.current).toBe(false);
    });
    await offline.close();
  });

  it('a rejected append does not leave the handle waiting for a write forever', async () => {
    let reject = true;
    const flaky: OfflineStore = {
      ...store,
      status: () => store.status(),
      subscribe: (listener) => store.subscribe(listener),
      get closed() {
        return store.closed;
      },
      append: (...args) =>
        reject ? Promise.reject(new Error('disk gone')) : store.append(...args),
    };
    const session = await openSessionWith(flaky);
    const offline = session.offline;
    if (!offline) throw new Error('no offline handle');
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'first edit' });
    await waitFor(() => {
      expect(offline.kept()).toBe(false);
    });
    reject = false;
    createItem(session.store, 'sticky', { x: 5, y: 5, text: 'second edit' });
    await waitFor(() => {
      expect(offline.kept()).toBe(true);
    });
  });

  it('is false without a handle', () => {
    const { result } = renderHook(() => useOfflineKept(null));
    expect(result.current).toBe(false);
  });
});

describe('the gates', () => {
  it('a board with a stored baseline opens and accepts edits with no socket and no server answer', async () => {
    const first = await openSession(onlineClient());
    await until(() => first.provider.synced);
    await leave(first);
    const socketsBefore = server.socketCount();

    const client = deadClient();
    const offline = { guest: false, writable: true, store, debounceMs: 5 };
    const { result } = renderHook(() =>
      useBoardSession(BOARD, maya, { client: () => client, offline }),
    );
    await waitFor(() => {
      expect(result.current).not.toBeNull();
    });
    const session = result.current;
    if (!session) throw new Error('no session');
    // `BoardScreen` opens the canvas for editing when `synced || session.restored`.
    expect(session.provider.synced).toBe(false);
    expect(session.restored).toBe(true);
    expect(session.store.sortedItems()).toHaveLength(2);
    createItem(session.store, 'sticky', { x: 0, y: 0, text: 'typed offline' });
    expect(session.store.sortedItems()).toHaveLength(3);
    // The dead client opened no socket of its own.
    expect(server.socketCount()).toBe(socketsBefore);
  });
});
