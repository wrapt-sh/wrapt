import { describe, expect, it } from 'vitest';
import { presentedFrames } from '../geometry/frames.ts';
import * as Y from 'yjs';
import { getItems } from '../model/doc.ts';
import { addItem, readAllItems, readItem, setGeometry } from '../model/items.ts';
import { getPlainText } from '../model/text.ts';
import { connectPeers, itemsJSON, makeItem } from '../testing/index.ts';
import {
  bringForward,
  bringToFront,
  convertToRefCard,
  createConnector,
  createItem,
  deleteSelection,
  duplicateItems,
  lockItems,
  moveItems,
  nudge,
  removeItems,
  reorderPresentation,
  reparentOnDrop,
  resizeItem,
  rotateItem,
  sendBackward,
  sendToBack,
  setConnectorEnds,
  setConnectorHeads,
  setConnectorLabel,
  setConnectorShape,
  setConnectorWaypoints,
  setFramePresentation,
  setItemData,
  setItemStyle,
  setItemText,
} from './commands.ts';
import {
  clipboardBoard,
  cloneDoc,
  countTransactions,
  id,
  idsOf,
  makeStore,
  must,
} from './fixtures.ts';

function order(store: ReturnType<typeof makeStore>['store']): string[] {
  return idsOf(store.sortedItems());
}

describe('createItem', () => {
  it('uses the per-type defaults and puts the item on top, in one transaction', () => {
    const { store, doc } = makeStore();
    const made: Record<string, string> = {};
    const count = countTransactions(doc, () => {
      made['sticky'] = must(createItem(store, 'sticky', { x: 10, y: 20 }));
    });
    expect(count).toBe(1);
    for (const type of ['text', 'shape', 'card', 'frame', 'image'] as const) {
      made[type] = must(createItem(store, type, { x: 0, y: 0, frame: null }));
    }
    const geometry = (type: string): unknown => store.item(must(made[type]))?.g;
    expect(geometry('sticky')).toEqual([10, 20, 150, 150, 0, null]);
    expect(geometry('text')).toEqual([0, 0, 200, 40, 0, null]);
    expect(geometry('shape')).toEqual([0, 0, 160, 90, 0, null]);
    expect(geometry('card')).toEqual([0, 0, 240, 74, 0, null]);
    expect(geometry('frame')).toEqual([0, 0, 360, 280, 0, null]);
    expect(geometry('image')).toEqual([0, 0, 240, 160, 0, null]);
    expect(store.item(must(made['sticky']))?.s).toEqual({ fill: 'light_yellow' });
    expect(store.item(must(made['shape']))?.s).toEqual({ shape: 'rect' });
    // Ranks strictly increase in creation order.
    expect(order(store)).toEqual(
      ['sticky', 'text', 'shape', 'card', 'frame', 'image'].map((type) => must(made[type])),
    );
    const zs = store.sortedItems().map((item) => item.z);
    expect(new Set(zs).size).toBe(zs.length);
    expect(store.item(must(made['sticky']))?.by).toBe('user:00000000-0000-7000-8000-000000000001');
  });

  it('applies style overrides, text and joins the frame under its centre', () => {
    const { store } = makeStore();
    const frame = must(createItem(store, 'frame', { x: 100, y: 100 }));
    const inside = must(
      createItem(store, 'sticky', { x: 150, y: 150, s: { fill: 'pink' }, text: 'hi' }),
    );
    const outside = must(createItem(store, 'sticky', { x: 900, y: 900 }));
    const forced = must(createItem(store, 'sticky', { x: 150, y: 150, frame: null }));
    expect(store.item(inside)?.g).toEqual([50, 50, 150, 150, 0, frame]);
    expect(store.item(inside)?.s).toEqual({ fill: 'pink' });
    expect(store.item(inside)?.text).toBe('hi');
    expect(store.item(outside)?.g[5]).toBeNull();
    expect(store.item(forced)?.g).toEqual([150, 150, 150, 150, 0, null]);
    const nested = must(createItem(store, 'frame', { x: 120, y: 120 }));
    expect(store.item(nested)?.g[5]).toBeNull();
  });

  it('refuses non-finite geometry', () => {
    const { store, doc } = makeStore();
    expect(createItem(store, 'sticky', { x: Number.NaN, y: 0 })).toBeUndefined();
    expect(countTransactions(doc, () => createItem(store, 'sticky', { x: 0, y: Infinity }))).toBe(
      0,
    );
  });
});

describe('moving and shaping', () => {
  it('moves a frame once and its children with it; a child alone moves relative', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    let moved: string[] = [];
    const count = countTransactions(doc, () => {
      moved = moveItems(store, [id('F'), id('A'), id('C')], 30, 40);
    });
    expect(count).toBe(1);
    expect(moved.sort()).toEqual([id('C'), id('F')].sort());
    expect(store.item(id('F'))?.g.slice(0, 2)).toEqual([130, 140]);
    expect(store.item(id('A'))?.g).toEqual([10, 10, 50, 50, 0, id('F')]);
    expect(store.item(id('C'))?.g.slice(0, 2)).toEqual([630, 140]);
    moveItems(store, [id('B')], 5, 5);
    expect(store.item(id('B'))?.g).toEqual([205, 55, 50, 50, 0, id('F')]);
  });

  it('does not move locked items and writes nothing for an empty move', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    lockItems(store, [id('C')]);
    expect(moveItems(store, [id('C')], 10, 10)).toEqual([]);
    expect(countTransactions(doc, () => moveItems(store, [id('A')], 0, 0))).toBe(0);
    expect(countTransactions(doc, () => moveItems(store, ['nothing'], 5, 5))).toBe(0);
    lockItems(store, [id('C')], false);
    expect(moveItems(store, [id('C')], 10, 10)).toEqual([id('C')]);
  });

  it('moves the free ends and waypoints of a selected connector, not attached ends', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    setConnectorWaypoints(store, id('AC'), [{ x: 300, y: 120 }]);
    moveItems(store, [id('FREE'), id('AC')], 10, 20);
    expect(store.item(id('FREE'))?.c).toMatchObject({ a: { x: 10, y: 20 }, b: { x: 60, y: 70 } });
    expect(store.item(id('AC'))?.c?.['a']).toMatchObject({ i: id('A') });
    expect(store.item(id('AC'))?.c?.['wp']).toEqual([[310, 140]]);
  });

  it('nudge is a complete gesture per key press', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    store.gestureEnd();
    nudge(store, [a], 1, 0);
    nudge(store, [a], 1, 0);
    expect(store.item(a)?.g[0]).toBe(2);
    store.undo();
    expect(store.item(a)?.g[0]).toBe(1);
  });

  it('resizes in one transaction, clamps size, and keeps children put when a frame corner moves', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    expect(
      countTransactions(doc, () => resizeItem(store, id('C'), { x: 600, y: 100, w: 0, h: 50 })),
    ).toBe(1);
    expect(store.item(id('C'))?.g).toEqual([600, 100, 1, 50, 0, null]);
    resizeItem(store, id('F'), { x: 80, y: 90, w: 420, h: 310 });
    expect(store.item(id('F'))?.g).toEqual([80, 90, 420, 310, 0, null]);
    // World position of A stayed (110, 110): relative to the new corner it is (30, 20).
    expect(store.item(id('A'))?.g).toEqual([30, 20, 50, 50, 0, id('F')]);
    lockItems(store, [id('C')]);
    expect(resizeItem(store, id('C'), { x: 0, y: 0, w: 5, h: 5 })).toBe(false);
    expect(resizeItem(store, 'nothing', { x: 0, y: 0, w: 5, h: 5 })).toBe(false);
  });

  it('rotates and normalises the angle', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    rotateItem(store, a, -90);
    expect(store.item(a)?.g[4]).toBe(270);
    rotateItem(store, a, 450);
    expect(store.item(a)?.g[4]).toBe(90);
    expect(rotateItem(store, a, Number.NaN)).toBe(false);
  });

  it('refuses to rotate kinds that do not rotate (BRD-FR-13)', () => {
    const { store } = makeStore();
    const card = must(createItem(store, 'card', { x: 0, y: 0 }));
    const frame = must(createItem(store, 'frame', { x: 200, y: 0 }));
    expect(rotateItem(store, card, 45)).toBe(false);
    expect(rotateItem(store, frame, 45)).toBe(false);
    expect(store.item(card)?.g[4]).toBe(0);
    expect(store.item(frame)?.g[4]).toBe(0);
    const shape = must(createItem(store, 'shape', { x: 400, y: 0 }));
    expect(rotateItem(store, shape, 45)).toBe(true);
  });

  it('resets an already rotated item of a non-rotating kind to 0 and refuses other angles', () => {
    const { store, doc } = makeStore();
    const card = must(createItem(store, 'card', { x: 0, y: 0 }));
    const g = must(store.item(card)).g;
    setGeometry(doc, card, [g[0], g[1], g[2], g[3], 30, g[5]]);
    expect(rotateItem(store, card, 45)).toBe(false);
    expect(store.item(card)?.g[4]).toBe(30);
    expect(rotateItem(store, card, 0)).toBe(true);
    expect(store.item(card)?.g[4]).toBe(0);
  });
});

describe('style, data, text, lock', () => {
  it('each is one transaction and touches `up`', () => {
    const { store, doc, clock } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    const b = must(createItem(store, 'sticky', { x: 200, y: 0 }));
    clock.t += 1000;
    expect(countTransactions(doc, () => setItemStyle(store, [a, b], { fill: 'pink' }))).toBe(1);
    expect(store.item(b)?.s['fill']).toBe('pink');
    expect(store.item(a)?.up).toBe(clock.t);
    expect(countTransactions(doc, () => setItemData(store, [a], { note: 'x' }))).toBe(1);
    expect(store.item(a)?.d).toEqual({ note: 'x' });
    setItemData(store, [a], { note: undefined });
    expect(store.item(a)?.d).toEqual({});
    expect(countTransactions(doc, () => setItemText(store, a, 'hello'))).toBe(1);
    expect(store.item(a)?.text).toBe('hello');
    expect(countTransactions(doc, () => lockItems(store, [a, b]))).toBe(1);
    expect(store.item(a)?.lock).toBe(true);
    lockItems(store, [a], false);
    expect(store.item(a)?.lock).toBe(false);
    expect(setItemStyle(store, ['nothing'], { fill: 'pink' })).toEqual([]);
  });

  it('refuses text on types without text and over the limit', () => {
    const { store } = makeStore();
    const image = must(createItem(store, 'image', { x: 0, y: 0 }));
    const sticky = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    expect(setItemText(store, image, 'x')).toBe(false);
    expect(setItemText(store, sticky, 'x'.repeat(20_001))).toBe(false);
    expect(setItemText(store, 'nothing', 'x')).toBe(false);
  });
});

describe('stacking order', () => {
  function stack(): { store: ReturnType<typeof makeStore>['store']; ids: string[] } {
    const { store } = makeStore();
    const ids = [0, 1, 2, 3].map((n) => must(createItem(store, 'sticky', { x: n * 200, y: 0 })));
    return { store, ids };
  }

  it('front, back, forward and backward, each in one transaction with distinct ranks', () => {
    const { store, ids } = stack();
    const [a, b, c, d] = ids as [string, string, string, string];
    expect(countTransactions(store.doc, () => bringToFront(store, [a]))).toBe(1);
    expect(order(store)).toEqual([b, c, d, a]);
    sendToBack(store, [d]);
    expect(order(store)).toEqual([d, b, c, a]);
    bringForward(store, [d]);
    expect(order(store)).toEqual([b, d, c, a]);
    sendBackward(store, [a]);
    expect(order(store)).toEqual([b, d, a, c]);
    bringForward(store, [b, d]);
    expect(order(store)).toEqual([a, b, d, c]);
    sendBackward(store, [b, d]);
    expect(order(store)).toEqual([b, d, a, c]);
    const zs = store.sortedItems().map((item) => item.z);
    expect(new Set(zs).size).toBe(4);
    // Already at the extreme: nothing is written.
    expect(countTransactions(store.doc, () => bringToFront(store, [c]))).toBe(0);
    expect(countTransactions(store.doc, () => sendToBack(store, [b]))).toBe(0);
    expect(countTransactions(store.doc, () => bringForward(store, [c]))).toBe(0);
    expect(countTransactions(store.doc, () => sendBackward(store, [b]))).toBe(0);
    expect(bringToFront(store, ['nothing'])).toBe(false);
  });

  it('stacks among non-frames without counting frames in between', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0, frame: null }));
    const frame = must(createItem(store, 'frame', { x: 900, y: 900 }));
    const b = must(createItem(store, 'sticky', { x: 300, y: 0, frame: null }));
    bringForward(store, [a]);
    expect(order(store)).toEqual([frame, b, a]);
  });

  it('reorders a frame child by global rank like any item', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    bringToFront(store, [id('A')]);
    expect(order(store).at(-1)).toBe(id('A'));
    expect(store.item(id('A'))?.g[5]).toBe(id('F'));
  });
});

describe('rank ties between peers (M2)', () => {
  it('two peers insert into one gap: both replicas order identically; a later bringForward makes distinct keys', () => {
    const base = makeStore(1);
    createItem(base.store, 'sticky', { x: 0, y: 0 });
    const peer = makeStore(2, cloneDoc(base.doc));
    // Both peers mint the key above the same top item: equal keys.
    const mine = must(createItem(base.store, 'sticky', { x: 300, y: 0 }));
    const theirs = must(createItem(peer.store, 'sticky', { x: 600, y: 0 }));
    expect(base.store.item(mine)?.z).toBe(peer.store.item(theirs)?.z);
    connectPeers(base.doc, peer.doc);
    const first = idsOf(readAllItems(base.doc));
    const second = idsOf(readAllItems(peer.doc));
    expect(first).toEqual(second);
    expect(itemsJSON(base.doc)).toEqual(itemsJSON(peer.doc));
    expect(base.store.item(mine)?.z).toBe(base.store.item(theirs)?.z);
    const [lower, upper] = [mine, theirs].sort() as [string, string];
    expect(first.slice(-2)).toEqual([lower, upper]);
    // Bring the lower one forward across the tie: the keys become distinct and the order flips.
    expect(bringForward(base.store, [lower])).toBe(true);
    connectPeers(base.doc, peer.doc);
    for (const doc of [base.doc, peer.doc]) {
      const items = readAllItems(doc);
      expect(idsOf(items).slice(-2)).toEqual([upper, lower]);
      const zs = items.map((item) => item.z);
      expect(new Set(zs).size).toBe(zs.length);
    }
    expect(itemsJSON(base.doc)).toEqual(itemsJSON(peer.doc));
  });

  it('the same for the presentation order `pr`', () => {
    const base = makeStore(1);
    const first = must(createItem(base.store, 'frame', { x: 0, y: 0 }));
    setFramePresentation(base.store, first, true);
    const peer = makeStore(2, cloneDoc(base.doc));
    const mine = must(createItem(base.store, 'frame', { x: 1000, y: 0 }));
    const theirs = must(createItem(peer.store, 'frame', { x: 2000, y: 0 }));
    setFramePresentation(base.store, mine, true);
    setFramePresentation(peer.store, theirs, true);
    expect(base.store.item(mine)?.pr).toBe(peer.store.item(theirs)?.pr);
    connectPeers(base.doc, peer.doc);
    const baseOrder = presentedFrames(readAllItems(base.doc));
    expect(baseOrder).toEqual(presentedFrames(readAllItems(peer.doc)));
    expect(baseOrder[0]).toBe(first);
    const [lower, upper] = [mine, theirs].sort() as [string, string];
    expect(baseOrder.slice(1)).toEqual([lower, upper]);
    expect(reorderPresentation(base.store, [lower], 'forward')).toBe(true);
    connectPeers(base.doc, peer.doc);
    for (const doc of [base.doc, peer.doc]) {
      const items = readAllItems(doc);
      expect(presentedFrames(items)).toEqual([first, upper, lower]);
      const prs = items.flatMap((item) => (item.pr === null ? [] : [item.pr]));
      expect(new Set(prs).size).toBe(3);
    }
  });

  it('presentation: add, remove, reorder', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'frame', { x: 0, y: 0 }));
    const b = must(createItem(store, 'frame', { x: 1000, y: 0 }));
    const sticky = must(createItem(store, 'sticky', { x: 0, y: 3000 }));
    expect(setFramePresentation(store, sticky, true)).toBe(false);
    expect(setFramePresentation(store, a, true)).toBe(true);
    expect(setFramePresentation(store, a, true)).toBe(false);
    setFramePresentation(store, b, true);
    expect(presentedFrames(store.sortedItems())).toEqual([a, b]);
    reorderPresentation(store, [b], 'front');
    reorderPresentation(store, [a], 'back');
    reorderPresentation(store, [b], 'back');
    expect(presentedFrames(store.sortedItems())).toEqual([b, a]);
    reorderPresentation(store, [b], 'backward');
    reorderPresentation(store, [b], 'forward');
    expect(presentedFrames(store.sortedItems())).toEqual([a, b]);
    setFramePresentation(store, a, false);
    expect(store.item(a)?.pr).toBeNull();
    expect(presentedFrames(store.sortedItems())).toEqual([b]);
  });
});

describe('frames', () => {
  it('reparentOnDrop moves a child in or out by its centre and keeps its world position', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    // Drag B (world 300,150) far out of the frame, then drop.
    moveItems(store, [id('B')], 500, 0);
    expect(store.item(id('B'))?.g[5]).toBe(id('F'));
    expect(countTransactions(doc, () => reparentOnDrop(store, id('B')))).toBe(1);
    expect(store.item(id('B'))?.g).toEqual([800, 150, 50, 50, 0, null]);
    // C dropped into the frame.
    moveItems(store, [id('C')], -400, 50);
    expect(reparentOnDrop(store, id('C'))).toBe(true);
    expect(store.item(id('C'))?.g).toEqual([100, 50, 100, 100, 0, id('F')]);
    expect(reparentOnDrop(store, id('C'))).toBe(false);
    expect(reparentOnDrop(store, id('F'))).toBe(false);
    expect(reparentOnDrop(store, id('AB'))).toBe(false);
  });
});

describe('delete and duplicate', () => {
  it('deleteSelection deletes a frame with its children and captures connectors', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    store.select([id('F')]);
    let removed: string[] = [];
    expect(countTransactions(doc, () => (removed = deleteSelection(store)))).toBe(1);
    expect(removed.sort()).toEqual([id('A'), id('B'), id('F')].sort());
    expect(store.item(id('AC'))?.c?.['a']).toMatchObject({ x: 160, y: 135, was: { i: id('A') } });
    expect(store.item(id('C'))).toBeDefined();
    expect(store.selection).toEqual([]);
  });

  it('can keep the children of a deleted frame, and never deletes locked items', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    lockItems(store, [id('C')]);
    expect(removeItems(store, [id('C')], { frameChildren: 'keep' })).toEqual([]);
    removeItems(store, [id('F')], { frameChildren: 'keep' });
    expect(store.item(id('A'))?.g).toEqual([110, 110, 50, 50, 0, null]);
    expect(store.item(id('F'))).toBeUndefined();
  });

  it('duplicateItems copies a frame with its children in one transaction and selects the copies', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    let created: string[] = [];
    const before = readAllItems(doc).length;
    expect(countTransactions(doc, () => (created = duplicateItems(store, [id('F')])))).toBe(1);
    expect(created).toHaveLength(3);
    expect(store.selection.slice().sort()).toEqual(created.slice().sort());
    expect(readAllItems(doc)).toHaveLength(before + 3);
    const copies = created.map((copy) => must(store.item(copy)));
    const frame = must(copies.find((item) => item.t === 'frame'));
    expect(frame.g).toEqual([120, 120, 400, 300, 0, null]);
    for (const child of copies.filter((item) => item.t !== 'frame')) {
      expect(child.g[5]).toBe(frame.id);
    }
    // One undo removes all three.
    store.undo();
    expect(readAllItems(doc)).toHaveLength(before);
  });

  it('duplicateItems of a connector with both items rewrites its references', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    const created = duplicateItems(store, [id('A'), id('B'), id('AB')], { x: 0, y: 500 });
    const connector = must(
      created.map((copy) => must(store.item(copy))).find((i) => i.t === 'connector'),
    );
    const copiedStickies = created.filter((copy) => store.item(copy)?.t === 'sticky');
    expect(copiedStickies).toHaveLength(2);
    const ends = [connector.c?.['a'], connector.c?.['b']] as { i: string }[];
    expect(ends.map((end) => end.i).sort()).toEqual(copiedStickies.slice().sort());
    expect(duplicateItems(store, ['nothing'])).toEqual([]);
  });
});

describe('connectors', () => {
  it('creates an attached connector with pt hints in one transaction', () => {
    const { store, doc } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0, frame: null }));
    const b = must(createItem(store, 'sticky', { x: 400, y: 100, frame: null }));
    let link: string | undefined;
    expect(
      countTransactions(doc, () => {
        link = createConnector(store, { i: a, s: 'r' }, { i: b });
      }),
    ).toBe(1);
    const item = must(store.item(must(link)));
    expect(item.t).toBe('connector');
    expect(item.c?.['shape']).toBe('elbow');
    expect(item.c?.['a']).toEqual({ i: a, s: 'r', o: 0.5, pt: [150, 75] });
    expect(item.c?.['b']).toMatchObject({ i: b, s: 'auto', o: 0.5 });
    expect(item.z > must(store.item(b)).z).toBe(true);
  });

  it('supports free ends and refuses missing items', () => {
    const { store } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    const link = must(createConnector(store, { i: a, s: 'b' }, { x: 75, y: 400 }, 'straight'));
    expect(store.item(link)?.c?.['b']).toEqual({ x: 75, y: 400 });
    expect(store.item(link)?.g).toEqual([75, 150, 0, 250, 0, null]);
    expect(createConnector(store, { i: 'nothing' }, { x: 0, y: 0 })).toBeUndefined();
  });

  it('edits shape, heads, ends, waypoints and label, each in one transaction', () => {
    const { store, doc } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0, frame: null }));
    const b = must(createItem(store, 'sticky', { x: 400, y: 0, frame: null }));
    const c = must(createItem(store, 'sticky', { x: 400, y: 400, frame: null }));
    const link = must(createConnector(store, { i: a }, { i: b }));
    expect(countTransactions(doc, () => setConnectorShape(store, link, 'curved'))).toBe(1);
    expect(store.item(link)?.c?.['shape']).toBe('curved');
    setConnectorHeads(store, link, { ah: 'dot', bh: 'none' });
    expect(store.item(link)?.c).toMatchObject({ ah: 'dot', bh: 'none' });
    expect(
      countTransactions(doc, () => setConnectorEnds(store, link, { b: { i: c, s: 't' } })),
    ).toBe(1);
    expect(store.item(link)?.c?.['b']).toMatchObject({ i: c, s: 't', pt: [475, 400] });
    expect(store.item(link)?.c?.['a']).toMatchObject({ i: a });
    setConnectorEnds(store, link, { a: { x: -50, y: -50 } });
    expect(store.item(link)?.c?.['a']).toEqual({ x: -50, y: -50 });
    expect(setConnectorEnds(store, link, { b: { i: 'nothing' } })).toBe(false);
    expect(
      countTransactions(doc, () => setConnectorWaypoints(store, link, [{ x: 10, y: 20 }])),
    ).toBe(1);
    expect(store.item(link)?.c?.['wp']).toEqual([[10, 20]]);
    setConnectorWaypoints(store, link, null);
    expect(store.item(link)?.c?.['wp']).toBeUndefined();
    expect(countTransactions(doc, () => setConnectorLabel(store, link, 'depends'))).toBe(1);
    expect(store.item(link)?.c?.['lb']).toBe('depends');
    setConnectorLabel(store, link, '');
    expect(store.item(link)?.c?.['lb']).toBeUndefined();
    expect(setConnectorShape(store, a, 'straight')).toBe(false);
    expect(readItem(doc, link)?.t).toBe('connector');
  });
});

describe('adjacent tied runs reorder atomically', () => {
  const ties = ['Zz', 'a0', 'a0', 'a0', 'a1', 'a1', 'a1', 'a2'];

  function expectDistinct(keys: readonly string[]): void {
    expect(new Set(keys).size).toBe(keys.length);
    for (let i = 1; i < keys.length; i += 1)
      expect((keys[i - 1] ?? '') < (keys[i] ?? '')).toBe(true);
  }

  it('z: bringForward of the second tied item across two tied runs', () => {
    const { store, doc } = makeStore();
    ties.forEach((z, i) => {
      addItem(doc, makeItem({ id: id(`i${i}`), g: [i * 10, 0, 5, 5, 0, null], z }));
    });
    expect(bringForward(store, [id('i5')])).toBe(true);
    const items = store.sortedItems();
    expect(idsOf(items)).toEqual(
      ['i0', 'i1', 'i2', 'i3', 'i4', 'i6', 'i5', 'i7'].map((name) => id(name)),
    );
    expectDistinct(items.map((item) => item.z));
  });

  it('z: sendBackward and bringToFront also work across adjacent tied runs', () => {
    const { store, doc } = makeStore();
    ties.forEach((z, i) => {
      addItem(doc, makeItem({ id: id(`i${i}`), g: [i * 10, 0, 5, 5, 0, null], z }));
    });
    expect(sendBackward(store, [id('i4')])).toBe(true);
    expect(idsOf(store.sortedItems()).slice(2, 5)).toEqual(
      ['i2', 'i4', 'i3'].map((name) => id(name)),
    );
    expectDistinct(store.sortedItems().map((item) => item.z));
    expect(bringToFront(store, [id('i1')])).toBe(true);
    expect(idsOf(store.sortedItems()).at(-1)).toBe(id('i1'));
    expectDistinct(store.sortedItems().map((item) => item.z));
  });

  it('pr: reorderPresentation across adjacent tied runs', () => {
    const { store, doc } = makeStore();
    ties.forEach((pr, i) => {
      addItem(
        doc,
        makeItem({
          id: id(`f${i}`),
          t: 'frame',
          g: [i * 500, 0, 400, 300, 0, null],
          z: `a${i}`,
          pr,
        }),
      );
    });
    expect(reorderPresentation(store, [id('f5')], 'forward')).toBe(true);
    const frames = presentedFrames(store.sortedItems());
    expect(frames).toEqual(
      ['f0', 'f1', 'f2', 'f3', 'f4', 'f6', 'f5', 'f7'].map((name) => id(name)),
    );
    expectDistinct(frames.map((frameId) => store.item(frameId)?.pr ?? ''));
  });
});

describe('connector label is a text fragment (ADR-0101 c.lb)', () => {
  function lbOf(doc: Y.Doc, link: string): unknown {
    const c = getItems(doc).get(link)?.get('c');
    return c instanceof Y.Map ? c.get('lb') : undefined;
  }

  it('stores c.lb as a Y.XmlFragment, edits it in place and never writes c.label', () => {
    const { store, doc } = makeStore();
    const a = must(createItem(store, 'sticky', { x: 0, y: 0, frame: null }));
    const b = must(createItem(store, 'sticky', { x: 400, y: 0, frame: null }));
    const link = must(createConnector(store, { i: a }, { i: b }));
    expect(setConnectorLabel(store, link, 'depends')).toBe(true);
    const fragment = lbOf(doc, link);
    expect(fragment).toBeInstanceOf(Y.XmlFragment);
    if (!(fragment instanceof Y.XmlFragment)) throw new Error('not a fragment');
    expect(getPlainText(fragment)).toBe('depends');
    expect(setConnectorLabel(store, link, 'depends on')).toBe(true);
    expect(lbOf(doc, link)).toBe(fragment);
    expect(getPlainText(fragment)).toBe('depends on');
    expect(getItems(doc).get(link)?.get('c')).toBeInstanceOf(Y.Map);
    expect((getItems(doc).get(link)?.get('c') as Y.Map<unknown>).has('label')).toBe(false);
    expect(store.item(link)?.c?.['lb']).toBe('depends on');
    setConnectorLabel(store, link, '');
    expect(lbOf(doc, link)).toBeUndefined();
  });

  it('merges concurrent label edits instead of replacing a scalar', () => {
    const base = makeStore(1);
    const a = must(createItem(base.store, 'sticky', { x: 0, y: 0, frame: null }));
    const b = must(createItem(base.store, 'sticky', { x: 400, y: 0, frame: null }));
    const link = must(createConnector(base.store, { i: a }, { i: b }));
    setConnectorLabel(base.store, link, 'ab');
    const peer = makeStore(2, cloneDoc(base.doc));
    const mine = lbOf(base.doc, link) as Y.XmlFragment;
    const theirs = lbOf(peer.doc, link) as Y.XmlFragment;
    setConnectorLabel(base.store, link, 'Xab');
    setConnectorLabel(peer.store, link, 'abY');
    connectPeers(base.doc, peer.doc);
    expect(getPlainText(mine)).toBe(getPlainText(theirs));
    expect(getPlainText(mine)).toBe('XabY');
  });
});

describe('convertToRefCard', () => {
  it('turns a sticky into a ref_card in one transaction and keeps id, geometry and frame', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    const before = must(store.item(id('A')));
    let ok = false;
    const count = countTransactions(doc, () => {
      ok = convertToRefCard(store, id('A'), 'T-205', 'Fix login');
    });
    expect(ok).toBe(true);
    expect(count).toBe(1);
    const after = must(store.item(id('A')));
    expect(after.t).toBe('ref_card');
    expect(after.g).toEqual(before.g);
    expect(after.g[5]).toBe(id('F'));
    expect(after.z).toBe(before.z);
    expect(after.text).toBe('');
    expect(after.s).toEqual({});
    expect(after.d).toEqual({ ref: 'T-205', title: 'Fix login' });
  });

  it('is undone as one step, restoring the sticky text', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    setItemText(store, id('A'), 'Call the customer');
    store.gestureEnd();
    convertToRefCard(store, id('A'), 'T-9', 'Call back');
    store.gestureEnd();
    expect(store.undo()).toBe(true);
    const restored = must(store.item(id('A')));
    expect(restored.t).toBe('sticky');
    expect(restored.text).toBe('Call the customer');
  });

  it('refuses other types, locked items, missing items and an empty ref', () => {
    const { store, doc } = makeStore();
    clipboardBoard(doc);
    expect(convertToRefCard(store, id('F'), 'T-1', 'x')).toBe(false);
    expect(convertToRefCard(store, 'nothing', 'T-1', 'x')).toBe(false);
    expect(convertToRefCard(store, id('A'), '', 'x')).toBe(false);
    lockItems(store, [id('C')]);
    expect(countTransactions(doc, () => convertToRefCard(store, id('C'), 'T-1', 'x'))).toBe(0);
    expect(must(store.item(id('C'))).t).toBe('sticky');
  });
});
