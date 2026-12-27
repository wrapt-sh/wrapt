import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { BoardIndex } from '../index-spatial/board-index.ts';
import { LOCAL_ORIGIN, createBoardDoc, getItems } from '../model/doc.ts';
import { deleteItems } from '../model/delete.ts';
import {
  addItem,
  indexById,
  readAllItems,
  readItem,
  reparent,
  setGeometry,
  setLock,
  setPresentationRank,
  setStyle,
  setZ,
} from '../model/items.ts';
import { setPlainText } from '../model/text.ts';
import type { BoardItem, Geometry } from '../model/types.ts';
import { makeBoardIndexOptions } from '../router/connector.ts';
import { connectPeers, createRng, makeItem } from '../testing/index.ts';
import {
  createConnector,
  createItem,
  deleteSelection,
  moveItems,
  setConnectorLabel,
  setItemStyle,
  setItemText,
} from './commands.ts';
import { cloneDoc, countTransactions, id, makeStore, must } from './fixtures.ts';
import { PATCH_SORT_LIMIT } from './snapshot.ts';
import type { BoardStore, DocChange } from './store.ts';

describe('BoardStore state', () => {
  it('keeps a snapshot until the document changes and notifies subscribers', () => {
    const { store } = makeStore();
    let calls = 0;
    const off = store.subscribe(() => {
      calls += 1;
    });
    const first = store.items();
    expect(store.items()).toBe(first);
    const created = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    expect(calls).toBeGreaterThan(0);
    expect(store.items()).not.toBe(first);
    expect(store.item(created)?.t).toBe('sticky');
    off();
    const seen = calls;
    createItem(store, 'sticky', { x: 10, y: 10 });
    expect(calls).toBe(seen);
  });

  it('manages the selection and prunes items that vanish', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    const b = must(createItem(store, 'sticky', { x: 200, y: 0 }));
    store.select([a, 'missing_item', a]);
    expect(store.selection).toEqual([a]);
    store.addToSelection([b]);
    expect(store.selection).toEqual([a, b]);
    store.removeFromSelection([a]);
    expect(store.selection).toEqual([b]);
    store.select([a, b]);
    deleteSelection(store);
    expect(store.selection).toEqual([]);
    store.select([a]);
    expect(store.selection).toEqual([]);
    store.clearSelection();
    expect(store.selection).toEqual([]);
  });

  it('prunes a selected item that another peer deletes', () => {
    const one = makeStore(1);
    const two = makeStore(2, cloneDoc(one.doc));
    const a = must(createItem(one.store, 'sticky', { x: 0, y: 0 }));
    connectPeers(one.doc, two.doc);
    one.store.select([a]);
    two.store.select([a]);
    deleteSelection(two.store);
    connectPeers(one.doc, two.doc);
    expect(one.store.selection).toEqual([]);
  });

  it('holds the viewport and notifies only on a change', () => {
    const { store } = makeStore();
    let calls = 0;
    store.subscribe(() => {
      calls += 1;
    });
    expect(store.viewport).toEqual({ x: 0, y: 0, zoom: 1 });
    store.setViewport({ x: 10, y: 20, zoom: 2 });
    store.setViewport({ x: 10, y: 20, zoom: 2 });
    expect(store.viewport).toEqual({ x: 10, y: 20, zoom: 2 });
    expect(calls).toBe(1);
  });

  it('keeps the spatial index in step with the document', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 1000, y: 1000 }));
    expect(store.index.hitTest({ x: 1010, y: 1010 })).toBe(a);
    moveItems(store, [a], 500, 0);
    expect(store.index.hitTest({ x: 1010, y: 1010 })).toBeUndefined();
    expect(store.index.hitTest({ x: 1510, y: 1010 })).toBe(a);
  });

  it('transact runs one transaction with the local origin and returns the result', () => {
    const { store, doc } = makeStore();
    const origins: unknown[] = [];
    doc.on('afterTransaction', (transaction) => {
      if (transaction.changed.size > 0) origins.push(transaction.origin);
    });
    const result = store.transact(() => {
      createItem(store, 'sticky', { x: 0, y: 0 });
      createItem(store, 'sticky', { x: 0, y: 0 });
      return 42;
    });
    expect(result).toBe(42);
    expect(origins).toEqual([LOCAL_ORIGIN]);
  });

  it('dispose stops notifications', () => {
    const { store } = makeStore();
    let calls = 0;
    store.subscribe(() => {
      calls += 1;
    });
    store.dispose();
    createItem(store, 'sticky', { x: 0, y: 0 });
    expect(calls).toBe(0);
    store.dispose();
  });
});

describe('undo and redo', () => {
  it('two gestures 100 ms apart undo separately', () => {
    const { store, clock } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    store.gestureEnd();
    clock.t += 100;
    moveItems(store, [a], 40, 0);
    store.gestureEnd();
    clock.t += 100;
    moveItems(store, [a], 0, 60);
    store.gestureEnd();
    expect(store.item(a)?.g.slice(0, 2)).toEqual([40, 60]);
    expect(store.undo()).toBe(true);
    expect(store.item(a)?.g.slice(0, 2)).toEqual([40, 0]);
    expect(store.undo()).toBe(true);
    expect(store.item(a)?.g.slice(0, 2)).toEqual([0, 0]);
    expect(store.item(a)?.up).toBe(1_700_000_000_000);
    expect(store.redo()).toBe(true);
    expect(store.item(a)?.g.slice(0, 2)).toEqual([40, 0]);
    expect(store.canRedo).toBe(true);
    expect(store.canUndo).toBe(true);
  });

  it('commands without gestureEnd inside the capture window merge into one step', () => {
    // Callers must call gestureEnd at every gesture boundary; without it two commands closer
    // than the capture timeout (500 ms) are one undo step.
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    store.gestureEnd();
    moveItems(store, [a], 10, 0);
    moveItems(store, [a], 0, 10);
    expect(store.undo()).toBe(true);
    expect(store.item(a)?.g.slice(0, 2)).toEqual([0, 0]);
    expect(store.item(a)).toBeDefined();
  });

  it('undo with nothing to undo does nothing', () => {
    const { store } = makeStore();
    expect(store.canUndo).toBe(false);
    expect(store.undo()).toBe(false);
    expect(store.redo()).toBe(false);
  });

  it('undo never reverts another peer', () => {
    const one = makeStore(1);
    const two = makeStore(2, cloneDoc(one.doc));
    const a = must(createItem(one.store, 'sticky', { x: 0, y: 0 }));
    one.store.gestureEnd();
    connectPeers(one.doc, two.doc);
    moveItems(one.store, [a], 100, 0);
    one.store.gestureEnd();
    // The other peer recolours the item and adds its own item in between.
    setItemStyle(two.store, [a], { fill: 'pink' });
    const theirs = must(createItem(two.store, 'sticky', { x: 500, y: 500 }));
    two.store.gestureEnd();
    connectPeers(one.doc, two.doc);
    expect(one.store.undo()).toBe(true);
    connectPeers(one.doc, two.doc);
    for (const doc of [one.doc, two.doc]) {
      expect(readItem(doc, a)?.g.slice(0, 2)).toEqual([0, 0]);
      expect(readItem(doc, a)?.s['fill']).toBe('pink');
      expect(readItem(doc, theirs)).toBeDefined();
    }
    // Their undo stack still holds only their own steps.
    expect(two.store.canUndo).toBe(true);
    two.store.undo();
    two.store.undo();
    connectPeers(one.doc, two.doc);
    expect(readItem(one.doc, theirs)).toBeUndefined();
    expect(readItem(one.doc, a)).toBeDefined();
  });

  it('typing within the capture window is one undo step', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    store.gestureEnd();
    for (const text of ['h', 'he', 'hel', 'hell', 'hello']) setItemText(store, a, text);
    expect(store.item(a)?.text).toBe('hello');
    store.undo();
    expect(store.item(a)?.text).toBe('');
    store.redo();
    expect(store.item(a)?.text).toBe('hello');
  });

  it('delete then undo restores the item and its connectors, redo deletes again', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0, text: 'alpha' }));
    const b = must(createItem(store, 'sticky', { x: 400, y: 0 }));
    const link = must(createConnector(store, { i: a, s: 'r' }, { i: b, s: 'l' }, 'straight'));
    store.gestureEnd();
    store.select([a]);
    deleteSelection(store);
    store.gestureEnd();
    expect(store.item(a)).toBeUndefined();
    const freed = store.item(link)?.c?.['a'];
    expect(freed).toMatchObject({ x: 150, y: 75, was: { i: a } });
    expect(store.undo()).toBe(true);
    expect(store.item(a)?.text).toBe('alpha');
    expect(store.item(link)?.c?.['a']).toMatchObject({ i: a, s: 'r' });
    expect(store.redo()).toBe(true);
    expect(store.item(a)).toBeUndefined();
    expect(store.item(link)?.c?.['a']).toMatchObject({ was: { i: a } });
  });

  it('a drag is many previews and ONE move command that undoes in one step (M4)', () => {
    const { store, clock } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 100, y: 100 }));
    store.gestureEnd();
    // The pointer is down: the tool keeps a transient preview and writes nothing to the
    // document, however long the drag takes (here 700 ms of manual clock).
    let previewX = 100;
    const written = countTransactions(store.doc, () => {
      for (let step = 0; step < 20; step += 1) {
        previewX += 10;
        clock.t += 35;
      }
    });
    expect(written).toBe(0);
    expect(store.item(a)?.g[0]).toBe(100);
    // Pointer up: one command, then the gesture boundary.
    const commits = countTransactions(store.doc, () => {
      moveItems(store, [a], previewX - 100, 30);
      store.gestureEnd();
    });
    expect(commits).toBe(1);
    expect(store.item(a)?.g.slice(0, 2)).toEqual([300, 130]);
    store.undo();
    expect(store.item(a)?.g.slice(0, 2)).toEqual([100, 100]);
  });

  it('notifies subscribers when the undo stack changes', () => {
    const { store } = makeStore();
    let calls = 0;
    store.subscribe(() => {
      calls += 1;
    });
    createItem(store, 'sticky', { x: 0, y: 0 });
    store.gestureEnd();
    const before = calls;
    store.undo();
    expect(calls).toBeGreaterThan(before);
    expect(readAllItems(store.doc)).toHaveLength(0);
  });
});

// Snapshot patching and the change feed (ADR-0101, plan fe-boards-canvas D1) ---------------------

const SETUP = 'setup';

function stickyId(index: number): string {
  return id(`s${String(index)}`);
}

function zOf(index: number): string {
  return `a${index.toString().padStart(4, '0')}`;
}

// 50 stickies (ids s0..s49, rank order = index order) plus one connector with a label.
function populate(doc: Y.Doc, count: number): void {
  doc.transact(() => {
    for (let index = 0; index < count; index += 1) {
      addItem(
        doc,
        makeItem({
          id: stickyId(index),
          g: [index * 10, 0, 50, 50, 0, null],
          z: zOf(index),
          text: `note ${String(index)}`,
        }),
        SETUP,
      );
    }
    addItem(
      doc,
      makeItem({
        id: id('link'),
        t: 'connector',
        g: [0, 0, 0, 0, 0, null],
        z: 'b0',
        c: { a: { x: 0, y: 0 }, b: { x: 10, y: 10 } },
      }),
      SETUP,
    );
  }, SETUP);
}

function expectEqualsRebuild(store: BoardStore): void {
  const full = readAllItems(store.doc);
  expect(store.sortedItems()).toEqual(full);
  expect([...store.items()]).toEqual([...indexById(full)]);
}

interface Before {
  byId: ReadonlyMap<string, BoardItem>;
  list: readonly BoardItem[];
  revision: number;
  orderRevision: number;
}

function capture(store: BoardStore): Before {
  return {
    byId: store.items(),
    list: store.sortedItems(),
    revision: store.revision,
    orderRevision: store.orderRevision,
  };
}

// Every item outside `changed` is the very same object in the new snapshots.
function expectIdentityExcept(store: BoardStore, before: Before, changed: readonly string[]): void {
  const now = store.items();
  for (const [itemId, value] of before.byId) {
    if (changed.includes(itemId)) expect(now.get(itemId)).not.toBe(value);
    else expect(now.get(itemId)).toBe(value);
  }
  const nowList = store.sortedItems();
  for (const value of before.list) {
    const found = nowList.find((entry) => entry.id === value.id);
    if (changed.includes(value.id)) expect(found).not.toBe(value);
    else expect(found).toBe(value);
  }
}

describe('BoardStore snapshot patching', () => {
  it('replaces only the changed item and does not touch the order revision', () => {
    const doc = createBoardDoc();
    populate(doc, 50);
    const { store } = makeStore(1, doc);
    const target = stickyId(20);
    const fragment = getItems(doc).get(target)?.get('tx');
    const edits: [string, string, () => void, (value: BoardItem) => boolean][] = [
      [
        'geometry',
        target,
        () => setGeometry(doc, target, [7, 8, 60, 60, 0, null]),
        (v) => v.g[0] === 7,
      ],
      [
        'style',
        target,
        () => setStyle(doc, target, { fill: 'mint' }),
        (v) => v.s['fill'] === 'mint',
      ],
      [
        'text',
        target,
        () => {
          if (fragment instanceof Y.XmlFragment) setPlainText(fragment, 'edited');
        },
        (v) => v.text === 'edited',
      ],
      ['lock', target, () => setLock(doc, target, true), (v) => v.lock],
      [
        'presentation rank',
        target,
        () => setPresentationRank(doc, target, 'a5'),
        (v) => v.pr === 'a5',
      ],
      [
        'connector label',
        id('link'),
        () => setConnectorLabel(store, id('link'), 'hello'),
        (v) => v.c?.['lb'] === 'hello',
      ],
    ];
    for (const [, changedId, run, check] of edits) {
      const before = capture(store);
      run();
      expect(check(must(store.item(changedId)))).toBe(true);
      expectIdentityExcept(store, before, [changedId]);
      expect(store.revision).toBe(before.revision + 1);
      expect(store.orderRevision).toBe(before.orderRevision);
      expectEqualsRebuild(store);
    }
  });

  it('bumps the order revision on a rank change, an add and a delete', () => {
    const doc = createBoardDoc();
    populate(doc, 50);
    const { store } = makeStore(1, doc);

    let before = capture(store);
    setZ(doc, stickyId(3), 'b5');
    expect(store.orderRevision).toBe(before.orderRevision + 1);
    expect(store.sortedItems().at(-1)?.id).toBe(stickyId(3));
    expectIdentityExcept(store, before, [stickyId(3)]);
    expectEqualsRebuild(store);

    before = capture(store);
    addItem(doc, makeItem({ id: id('fresh'), z: zOf(10) + 'm' }));
    expect(store.orderRevision).toBe(before.orderRevision + 1);
    expect(store.item(id('fresh'))).toBeDefined();
    expectIdentityExcept(store, before, []);
    expectEqualsRebuild(store);

    before = capture(store);
    deleteItems(doc, [stickyId(7)], { frameChildren: 'keep' });
    expect(store.orderRevision).toBe(before.orderRevision + 1);
    expect(store.item(stickyId(7))).toBeUndefined();
    expectIdentityExcept(store, before, [stickyId(7)]);
    expectEqualsRebuild(store);
  });

  it('equals a full rebuild after remote updates, undo and redo', () => {
    const doc = createBoardDoc();
    populate(doc, 12);
    const { store } = makeStore(1, doc);
    const replica = cloneDoc(doc);
    setGeometry(replica, stickyId(2), [500, 500, 50, 50, 0, null], 'remote');
    addItem(replica, makeItem({ id: id('remote'), z: 'a9' }), 'remote');
    deleteItems(replica, [stickyId(4)], { frameChildren: 'keep' }, 'remote');
    Y.applyUpdate(
      store.doc,
      Y.encodeStateAsUpdate(replica, Y.encodeStateVector(store.doc)),
      'sync',
    );
    expectEqualsRebuild(store);
    expect(store.item(id('remote'))).toBeDefined();
    expect(store.item(stickyId(4))).toBeUndefined();

    moveItems(store, [stickyId(1)], 30, 30);
    store.gestureEnd();
    setItemStyle(store, [stickyId(5)], { fill: 'sky' });
    store.gestureEnd();
    expectEqualsRebuild(store);
    expect(store.undo()).toBe(true);
    expectEqualsRebuild(store);
    expect(store.undo()).toBe(true);
    expectEqualsRebuild(store);
    expect(store.redo()).toBe(true);
    expectEqualsRebuild(store);
    expect(store.redo()).toBe(true);
    expectEqualsRebuild(store);
  });

  it('equals a full rebuild after a frame move, a reparent, an unknown type and a replaced item', () => {
    const doc = createBoardDoc();
    populate(doc, 6);
    addItem(
      doc,
      makeItem({ id: id('frame'), t: 'frame', g: [100, 100, 400, 300, 0, null], z: 'a0' }),
    );
    addItem(doc, makeItem({ id: id('kid'), g: [10, 10, 50, 50, 0, id('frame')], z: 'a1' }));
    const { store } = makeStore(1, doc);

    setGeometry(doc, id('frame'), [200, 200, 400, 300, 0, null]);
    expectEqualsRebuild(store);
    expect(store.item(id('kid'))?.g[5]).toBe(id('frame'));

    reparent(doc, id('kid'), null);
    expectEqualsRebuild(store);
    expect(store.item(id('kid'))?.g[5]).toBeNull();
    reparent(doc, id('kid'), id('frame'));
    expectEqualsRebuild(store);

    const itemsMap = getItems(doc);
    doc.transact(() => {
      itemsMap.get(id('frame'))?.set('t', 'bogus');
    });
    expect(store.item(id('frame'))).toBeUndefined();
    expectEqualsRebuild(store);
    doc.transact(() => {
      itemsMap.get(id('frame'))?.set('t', 'frame');
    });
    expect(store.item(id('frame'))?.t).toBe('frame');
    expectEqualsRebuild(store);

    doc.transact(() => {
      const replacement = new Y.Map<unknown>();
      itemsMap.set(stickyId(2), replacement);
      replacement.set('t', 'sticky');
      replacement.set('g', [1, 2, 3, 4, 0, null]);
      replacement.set('z', 'a9');
    });
    expect(store.item(stickyId(2))?.g).toEqual([1, 2, 3, 4, 0, null]);
    expectEqualsRebuild(store);
  });

  it('keeps the other 999 snapshot objects of a 1,000-item board', () => {
    const doc = createBoardDoc();
    populate(doc, 999);
    const { store } = makeStore(1, doc);
    expect(store.sortedItems()).toHaveLength(1000);
    const before = capture(store);
    setGeometry(doc, stickyId(500), [1, 1, 50, 50, 0, null]);
    const list = store.sortedItems();
    expect(list).not.toBe(before.list);
    expect(list).toHaveLength(1000);
    let same = 0;
    for (const value of before.byId.values()) {
      if (store.items().get(value.id) === value) same += 1;
    }
    expect(same).toBe(999);
    let sameInList = 0;
    list.forEach((value, index) => {
      if (before.list[index] === value) sameInList += 1;
    });
    expect(sameInList).toBe(999);
  });
});

describe('BoardStore change feed', () => {
  it('delivers one DocChange per transaction with before and after of the touched ids', () => {
    const doc = createBoardDoc();
    populate(doc, 5);
    const { store } = makeStore(1, doc);
    const changes: DocChange[] = [];
    const off = store.subscribeDoc((change) => changes.push(change));

    const old = must(store.item(stickyId(1)));
    doc.transact(() => {
      setGeometry(doc, stickyId(1), [9, 9, 50, 50, 0, null]);
      setStyle(doc, stickyId(2), { fill: 'x' });
      addItem(doc, makeItem({ id: id('born'), z: 'a9' }));
      getItems(doc).delete(stickyId(3));
    }, LOCAL_ORIGIN);
    expect(changes).toHaveLength(1);
    const change = must(changes[0]);
    expect(change.revision).toBe(store.revision);
    expect(change.local).toBe(true);
    expect([...change.deltas.keys()].sort()).toEqual(
      [stickyId(1), stickyId(2), id('born'), stickyId(3)].sort(),
    );
    expect(change.deltas.get(stickyId(1))?.before).toBe(old);
    expect(change.deltas.get(stickyId(1))?.after).toBe(store.item(stickyId(1)));
    expect(change.deltas.get(id('born'))?.before).toBeUndefined();
    expect(change.deltas.get(id('born'))?.after).toBe(store.item(id('born')));
    expect(change.deltas.get(stickyId(3))?.before).toBeDefined();
    expect(change.deltas.get(stickyId(3))?.after).toBeUndefined();

    off();
    setGeometry(doc, stickyId(1), [1, 1, 50, 50, 0, null]);
    expect(changes).toHaveLength(1);
  });

  it('marks undo local and a remote update not local, and prunes a remotely deleted selection', () => {
    const doc = createBoardDoc();
    populate(doc, 5);
    const { store } = makeStore(1, doc);
    const changes: DocChange[] = [];
    store.subscribeDoc((change) => changes.push(change));

    moveItems(store, [stickyId(0)], 10, 10);
    store.gestureEnd();
    expect(must(changes.at(-1)).local).toBe(true);
    store.undo();
    expect(changes).toHaveLength(2);
    expect(must(changes.at(-1)).local).toBe(true);
    expect([...must(changes.at(-1)).deltas.keys()]).toEqual([stickyId(0)]);

    const replica = cloneDoc(doc);
    deleteItems(replica, [stickyId(2)], { frameChildren: 'keep' }, 'remote');
    store.select([stickyId(2), stickyId(3)]);
    Y.applyUpdate(doc, Y.encodeStateAsUpdate(replica, Y.encodeStateVector(doc)), 'sync');
    expect(changes).toHaveLength(3);
    expect(must(changes.at(-1)).local).toBe(false);
    expect([...must(changes.at(-1)).deltas.keys()]).toEqual([stickyId(2)]);
    expect(store.selection).toEqual([stickyId(3)]);
  });

  it('drops doc listeners on dispose', () => {
    const doc = createBoardDoc();
    populate(doc, 2);
    const { store } = makeStore(1, doc);
    let calls = 0;
    store.subscribeDoc(() => {
      calls += 1;
    });
    store.dispose();
    setGeometry(doc, stickyId(0), [3, 3, 50, 50, 0, null]);
    expect(calls).toBe(0);
  });
});

// A seeded random walk: after every step the snapshots equal a full rebuild, untouched items keep
// identity, and the store's spatial index equals a freshly built one.
describe('BoardStore seeded sequence', () => {
  it('stays equal to a full rebuild and to a fresh index over 300 operations', () => {
    const rng = createRng(20261202);
    const doc = createBoardDoc();
    const frames = [id('frameA'), id('frameB')];
    doc.transact(() => {
      frames.forEach((frameId, index) => {
        addItem(
          doc,
          makeItem({
            id: frameId,
            t: 'frame',
            g: [index * 700, 0, 600, 400, 0, null],
            z: zOf(index),
          }),
          SETUP,
        );
      });
      for (let index = 0; index < 20; index += 1) {
        const parent = index % 3 === 0 ? (frames[index % 2] ?? null) : null;
        addItem(
          doc,
          makeItem({
            id: stickyId(index),
            g: [20 + index * 15, 30 + index * 5, 60, 40, 0, parent],
            z: zOf(10 + index),
            text: 't',
          }),
          SETUP,
        );
      }
      addItem(
        doc,
        makeItem({
          id: id('cn0'),
          t: 'connector',
          g: [0, 0, 0, 0, 0, null],
          z: 'b0',
          c: { a: { i: stickyId(0), s: 'r', o: 0.5 }, b: { i: stickyId(1), s: 'l', o: 0.5 } },
        }),
        SETUP,
      );
      addItem(
        doc,
        makeItem({
          id: id('cn1'),
          t: 'connector',
          g: [0, 0, 0, 0, 0, null],
          z: 'b1',
          c: { a: { i: frames[0] ?? '', s: 'r', o: 0.5 }, b: { i: stickyId(3), s: 'l', o: 0.5 } },
        }),
        SETUP,
      );
    }, SETUP);
    const { store } = makeStore(3, doc);
    const replica = cloneDoc(doc);
    const itemsMap = getItems(doc);
    let counter = 0;
    let bulkDone = false;
    let unknownFrame: string | undefined;

    const pick = (): string | undefined => {
      const keys = [...itemsMap.keys()];
      return keys[Math.floor(rng() * keys.length)];
    };
    const touchedIds = new Set<string>();
    store.subscribeDoc((change) => {
      for (const key of change.deltas.keys()) touchedIds.add(key);
    });

    for (let step = 0; step < 300; step += 1) {
      touchedIds.clear();
      const before = new Map(store.items());
      const choice = step === 100 && !bulkDone ? 99 : Math.floor(rng() * 12);
      const target = pick();
      const current = target === undefined ? undefined : readItem(doc, target);
      switch (choice) {
        case 0:
        case 1:
          if (current && current.t !== 'connector') {
            const g: Geometry = [
              Math.round(rng() * 800),
              Math.round(rng() * 500),
              40 + Math.round(rng() * 100),
              30 + Math.round(rng() * 60),
              0,
              current.g[5],
            ];
            setGeometry(doc, current.id, g);
          }
          break;
        case 2:
          if (current) setStyle(doc, current.id, { fill: `c${String(step)}` });
          break;
        case 3:
          if (current?.t === 'sticky') {
            const fragment = itemsMap.get(current.id)?.get('tx');
            if (fragment instanceof Y.XmlFragment) setPlainText(fragment, `text ${String(step)}`);
          }
          break;
        case 4: {
          counter += 1;
          const parent = rng() < 0.4 ? frames[Math.floor(rng() * 2)] : undefined;
          const parentId =
            parent !== undefined && itemsMap.get(parent)?.get('t') === 'frame' ? parent : null;
          addItem(
            doc,
            makeItem({
              id: id(`n${String(counter)}`),
              g: [Math.round(rng() * 500), Math.round(rng() * 300), 50, 50, 0, parentId],
              z: `a${String(Math.floor(rng() * 9000)).padStart(4, '0')}`,
            }),
          );
          break;
        }
        case 5:
          if (current) {
            deleteItems(doc, [current.id], { frameChildren: rng() < 0.5 ? 'keep' : 'delete' });
          }
          break;
        case 6: {
          // A remote edit from the replica.
          Y.applyUpdate(replica, Y.encodeStateAsUpdate(doc, Y.encodeStateVector(replica)), 'sync');
          const remoteTarget = [...getItems(replica).keys()][Math.floor(rng() * 5)];
          const remote = remoteTarget === undefined ? undefined : readItem(replica, remoteTarget);
          if (remote && remote.t !== 'connector') {
            setGeometry(
              replica,
              remote.id,
              [
                Math.round(rng() * 900),
                Math.round(rng() * 600),
                remote.g[2],
                remote.g[3],
                0,
                remote.g[5],
              ],
              'remote',
            );
          }
          counter += 1;
          addItem(replica, makeItem({ id: id(`r${String(counter)}`), z: zOf(counter) }), 'remote');
          Y.applyUpdate(doc, Y.encodeStateAsUpdate(replica, Y.encodeStateVector(doc)), 'sync');
          break;
        }
        case 7:
          store.undo();
          break;
        case 8:
          store.redo();
          break;
        case 9:
          if (current)
            setZ(doc, current.id, `a${String(Math.floor(rng() * 9000)).padStart(4, '0')}`);
          break;
        case 10: {
          if (unknownFrame === undefined) {
            const frameId = frames[Math.floor(rng() * 2)];
            if (frameId !== undefined && itemsMap.has(frameId)) {
              doc.transact(() => {
                itemsMap.get(frameId)?.set('t', 'bogus');
              }, SETUP);
              unknownFrame = frameId;
            }
          } else {
            const frameId = unknownFrame;
            doc.transact(() => {
              itemsMap.get(frameId)?.set('t', 'frame');
            }, SETUP);
            unknownFrame = undefined;
          }
          break;
        }
        case 11:
          if (current?.t === 'sticky') {
            const frameId = frames[Math.floor(rng() * 2)] ?? null;
            const parentIsFrame = frameId !== null && itemsMap.get(frameId)?.get('t') === 'frame';
            reparent(doc, current.id, rng() < 0.3 || !parentIsFrame ? null : frameId);
          }
          break;
        default: {
          // More than PATCH_SORT_LIMIT items in one transaction.
          bulkDone = true;
          doc.transact(() => {
            for (let index = 0; index < PATCH_SORT_LIMIT + 10; index += 1) {
              counter += 1;
              addItem(
                doc,
                makeItem({
                  id: id(`b${String(counter)}`),
                  g: [index * 5, 600, 40, 40, 0, null],
                  z: `a${String(Math.floor(rng() * 9000)).padStart(4, '0')}`,
                }),
              );
            }
          }, LOCAL_ORIGIN);
          break;
        }
      }
      store.gestureEnd();

      expectEqualsRebuild(store);
      for (const [itemId, value] of before) {
        if (!touchedIds.has(itemId) && store.items().has(itemId)) {
          expect(store.items().get(itemId)).toBe(value);
        }
      }
      const fresh = new BoardIndex(doc, makeBoardIndexOptions());
      try {
        expect(store.index.size).toBe(fresh.size);
        for (const itemId of itemsMap.keys()) {
          expect(store.index.entry(itemId)).toEqual(fresh.entry(itemId));
        }
      } finally {
        fresh.dispose();
      }
    }
    expect(bulkDone).toBe(true);
  });
});
