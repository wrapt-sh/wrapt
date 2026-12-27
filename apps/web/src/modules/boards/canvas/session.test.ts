import { addItem, createItem, type BoardItem } from '@wrapt/board-engine';
import { createCollabClient, type CollabClient } from '@wrapt/editor/provider';
import { createCollabTestServer, type CollabTestServer } from '@wrapt/editor/testing';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import type { Transaction } from 'yjs';
import { createBoardSession, type BoardSession } from './session';

/*
 * The board session against the collaboration test server (BD3 T3): sync, undo of one's own
 * changes only, a drag writes nothing until release, the BD3 interaction filter leaves
 * connectors and frames untouched, read-only, role loss.
 */

const BOARD = '0198f0c0-3000-7000-8000-000000000001';
const maya = { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' };
const tom = { id: '0192f3a0-0000-7000-8000-000000000002', name: 'Tom Becker' };
const USER = 'user:seed';

let server: CollabTestServer;
const clients: CollabClient[] = [];
const sessions: BoardSession[] = [];

const id = (name: string): string => name.padEnd(12, '_');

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
  addItem(
    doc,
    {
      ...base,
      id: id('F'),
      t: 'frame',
      g: [0, 400, 400, 300, 0, null],
      z: 'a2',
      d: { title: 'Next' },
    },
    'seed',
  );
  addItem(
    doc,
    {
      ...base,
      id: id('C'),
      t: 'connector',
      g: [0, 0, 0, 0, 0, null],
      z: 'a3',
      c: { a: { x: 200, y: 700 }, b: { x: 300, y: 700 }, shape: 'straight' },
    },
    'seed',
  );
}

function open(user: { id: string; name: string }): BoardSession {
  const client = createCollabClient({
    url: 'ws://boards.example/api/v1/boards/collab',
    WebSocket: server.socketFactory(user.id),
  });
  clients.push(client);
  const session = createBoardSession({ docRef: BOARD, user, client });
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

const synced = (s: BoardSession): Promise<void> => until(() => s.provider.synced);
const item = (s: BoardSession, name: string): BoardItem => {
  const found = s.store.item(id(name));
  if (!found) throw new Error(`item ${name} missing`);
  return found;
};

beforeEach(() => {
  server = createCollabTestServer({ acks: 'auto', flushMs: 20 });
  seed();
});
afterEach(() => {
  for (const s of sessions.splice(0)) s.destroy();
  for (const c of clients.splice(0)) c.close();
  server.dispose();
});

describe('board session', () => {
  it('syncs the document and shows saved', async () => {
    const a = open(maya);
    await synced(a);
    expect(a.store.sortedItems().map((i) => i.t)).toEqual([
      'sticky',
      'sticky',
      'frame',
      'connector',
    ]);
    expect(a.provider.saveState).toBe('saved');
    expect(a.provider.access?.readOnly).toBe(false);
  });

  it('shows a change of one person to the other and saves it', async () => {
    const a = open(maya);
    const b = open(tom);
    await Promise.all([synced(a), synced(b)]);
    createItem(a.store, 'sticky', { x: 0, y: 0, text: 'from Maya' });
    expect(a.provider.unpersisted).toBe(true);
    await until(() => b.store.sortedItems().length === 5);
    await until(() => !a.provider.unpersisted);
    expect(a.provider.saveState).toBe('saved');
  });

  it('undoes only the changes of its own person', async () => {
    const a = open(maya);
    const b = open(tom);
    await Promise.all([synced(a), synced(b)]);
    const mine = createItem(a.store, 'sticky', { x: 0, y: 0, text: 'mine' });
    a.store.gestureEnd();
    await until(() => b.store.sortedItems().length === 5);
    const theirs = createItem(b.store, 'sticky', { x: 50, y: 50, text: 'theirs' });
    b.store.gestureEnd();
    await until(() => a.store.sortedItems().length === 6);

    expect(a.store.undo()).toBe(true);
    expect(a.store.item(mine ?? '')).toBeUndefined();
    expect(a.store.item(theirs ?? '')).toBeDefined();
    expect(a.store.canUndo).toBe(false);
    await until(() => b.store.item(mine ?? '') === undefined);
    expect(b.store.item(theirs ?? '')).toBeDefined();
    expect(b.store.canUndo).toBe(true);
  });

  it('writes nothing while a card is dragged and one undo step on release', async () => {
    const a = open(maya);
    await synced(a);
    const transactions: number[] = [];
    a.doc.on('afterTransaction', (t: Transaction) => {
      if (t.changed.size > 0) transactions.push(t.changed.size);
    });
    const from = { x: 175, y: 175 };
    const input = (type: 'down' | 'move' | 'up', at: { x: number; y: number }) =>
      a.controller.pointer({
        type,
        world: at,
        screen: at,
        shift: false,
        alt: false,
        meta: false,
        button: 0,
        time: 0,
      });
    input('down', from);
    for (let step = 1; step <= 8; step += 1)
      input('move', { x: from.x + step * 20, y: from.y + step * 10 });
    expect(transactions).toEqual([]);
    expect(item(a, 'A').g[0]).toBe(100);
    input('up', { x: from.x + 160, y: from.y + 80 });
    expect(transactions).toHaveLength(1);
    expect(item(a, 'A').g[0]).not.toBe(100);
    expect(a.store.undo()).toBe(true);
    expect(item(a, 'A').g.slice(0, 2)).toEqual([100, 100]);
    expect(a.store.canUndo).toBe(false);
  });

  it('lets connectors, frames and files take part in marquee, select all and delete', async () => {
    const a = open(maya);
    await synced(a);
    // A file card (a V1 kind) is selectable like any other item.
    addItem(
      a.doc,
      {
        id: id('X'),
        t: 'file',
        g: [450, 450, 80, 80, 0, null],
        z: 'a4',
        by: USER,
        ts: 1_700_000_000_000,
      },
      'seed',
    );
    const pointer = (type: 'down' | 'move' | 'up', at: { x: number; y: number }) =>
      a.controller.pointer({
        type,
        world: at,
        screen: at,
        shift: false,
        alt: false,
        meta: false,
        button: 0,
        time: 0,
      });

    // A click on the connector and on the frame border now selects them.
    pointer('down', { x: 250, y: 700 });
    pointer('up', { x: 250, y: 700 });
    expect(a.store.selection).toEqual([id('C')]);
    pointer('down', { x: 200, y: 400 });
    pointer('up', { x: 200, y: 400 });
    expect(a.store.selection).toEqual([id('F')]);
    // A click on the file selects it.
    pointer('down', { x: 490, y: 490 });
    pointer('up', { x: 490, y: 490 });
    expect(a.store.selection).toEqual([id('X')]);

    // A marquee over everything selects the stickies, the frame, the connector and the file.
    pointer('down', { x: -50, y: -50 });
    pointer('move', { x: 900, y: 900 });
    pointer('up', { x: 900, y: 900 });
    expect([...a.store.selection].sort()).toEqual([id('A'), id('B'), id('C'), id('F'), id('X')]);

    // Select all, the same.
    a.store.clearSelection();
    a.controller.run({ type: 'select-all' });
    expect([...a.store.selection].sort()).toEqual([id('A'), id('B'), id('C'), id('F'), id('X')]);

    // Delete takes all five.
    a.controller.run({ type: 'delete' });
    expect(a.store.item(id('A'))).toBeUndefined();
    expect(a.store.item(id('F'))).toBeUndefined();
    expect(a.store.item(id('C'))).toBeUndefined();
    expect(a.store.item(id('X'))).toBeUndefined();
  });

  it('joins a viewer read-only and follows a change of role', async () => {
    server.setRole(BOARD, tom.id, 'viewer');
    const b = open(tom);
    await synced(b);
    await until(() => b.provider.access?.readOnly === true);
    expect(b.provider.saveState).toBe('saved');
    server.setRole(BOARD, tom.id, 'editor');
    await until(() => b.provider.access?.readOnly === false);
  });

  it('reports the end of access', async () => {
    const b = open(tom);
    await synced(b);
    server.close(BOARD, 'removed', tom.id);
    await until(() => b.provider.closed === 'removed');
  });

  it('goes offline when the socket drops', async () => {
    const a = open(maya);
    await synced(a);
    server.dropSocket(maya.id);
    await until(() => a.provider.status === 'offline');
  });

  it('destroy is safe twice', async () => {
    const a = open(maya);
    await synced(a);
    a.destroy();
    expect(() => {
      a.destroy();
    }).not.toThrow();
  });
});
