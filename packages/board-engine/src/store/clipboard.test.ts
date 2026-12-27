import { describe, expect, it } from 'vitest';
import { readAllItems } from '../model/items.ts';
import type { PortableBoard, PortableItem } from '../portable/types.ts';
import { copySelection, cutSelection, pasteClipboard } from './clipboard.ts';
import {
  clipboardBoard,
  cloneDoc,
  countTransactions,
  countUpdates,
  id,
  makeStore,
  must,
} from './fixtures.ts';
import { createItem } from './commands.ts';

function payload(text: string): PortableBoard {
  return JSON.parse(text) as PortableBoard;
}

function find(board: PortableBoard, name: string): PortableItem {
  return must(board.items.find((item) => item.id === id(name)));
}

function setup(): ReturnType<typeof makeStore> {
  const made = makeStore();
  clipboardBoard(made.doc);
  return made;
}

describe('copySelection closure (M1)', () => {
  it('writes nothing for an empty selection', () => {
    const { store } = setup();
    expect(copySelection(store)).toBe('');
  });

  it('a child copied without its frame gets world coordinates and no parent', () => {
    const { store } = setup();
    store.select([id('A')]);
    const board = payload(copySelection(store));
    expect(board.items).toHaveLength(1);
    const child = find(board, 'A');
    expect(child.x).toBe(110);
    expect(child.y).toBe(110);
    expect(child.p).toBeUndefined();
    expect(child.text).toBe('alpha');
  });

  it('a frame brings its children, which stay frame-relative', () => {
    const { store } = setup();
    store.select([id('F')]);
    const board = payload(copySelection(store));
    expect(board.items.map((item) => item.id).sort()).toEqual([id('A'), id('B'), id('F')].sort());
    expect(find(board, 'A')).toMatchObject({ x: 10, y: 10, p: id('F') });
    expect(find(board, 'F')).toMatchObject({ x: 100, y: 100 });
  });

  it('a partially attached connector detaches to a free end at its current world point', () => {
    const { store } = setup();
    store.select([id('A'), id('AC')]);
    const board = payload(copySelection(store));
    const connector = find(board, 'AC');
    expect(connector.c?.['a']).toMatchObject({ i: id('A') });
    // C is not copied: its end becomes the free point where it sits on C's left side.
    expect(connector.c?.['b']).toEqual({ x: 600, y: 150 });
  });

  it('a connector alone has two free ends; one inside a copied frame stays attached', () => {
    const { store } = setup();
    store.select([id('AC')]);
    const alone = find(payload(copySelection(store)), 'AC');
    expect(alone.c?.['a']).toEqual({ x: 160, y: 135 });
    expect(alone.c?.['b']).toEqual({ x: 600, y: 150 });
    store.select([id('F'), id('AB')]);
    const inside = find(payload(copySelection(store)), 'AB');
    expect(inside.c?.['a']).toMatchObject({ i: id('A') });
    expect(inside.c?.['b']).toMatchObject({ i: id('B') });
  });
});

describe('pasteClipboard', () => {
  it('pastes a child-only copy at world coordinates, offset once', () => {
    const { store, doc } = setup();
    store.select([id('A')]);
    const text = copySelection(store);
    let pasted = false;
    expect(countTransactions(doc, () => (pasted = pasteClipboard(store, text)))).toBe(1);
    expect(pasted).toBe(true);
    const copy = must(store.item(must(store.selection[0])));
    expect(store.selection).toHaveLength(1);
    expect(copy.id).not.toBe(id('A'));
    expect(copy.g).toEqual([130, 130, 50, 50, 0, null]);
    expect(copy.text).toBe('alpha');
    expect(copy.by).toBe('user:00000000-0000-7000-8000-000000000001');
    expect(store.item(id('A'))?.g).toEqual([10, 10, 50, 50, 0, id('F')]);
  });

  it('pastes a frame with its children: new ids, relative children, root offset once', () => {
    const { store, doc } = setup();
    store.select([id('F')]);
    const text = copySelection(store);
    const before = readAllItems(doc).length;
    expect(pasteClipboard(store, text)).toBe(true);
    expect(readAllItems(doc)).toHaveLength(before + 3);
    const copies = store.selection.map((copy) => must(store.item(copy)));
    const frame = must(copies.find((item) => item.t === 'frame'));
    expect(frame.id).not.toBe(id('F'));
    expect(frame.g).toEqual([120, 120, 400, 300, 0, null]);
    const kids = copies.filter((item) => item.t === 'sticky');
    expect(kids).toHaveLength(2);
    for (const kid of kids) expect(kid.g[5]).toBe(frame.id);
    expect(kids.map((kid) => kid.g.slice(0, 2)).sort()).toEqual([
      [10, 10],
      [200, 50],
    ]);
    // Everything pasted ranks above the original board.
    const topOriginal = must(store.item(id('FREE'))).z;
    for (const item of copies) expect(item.z > topOriginal).toBe(true);
  });

  it('rewrites a partially attached connector: attached end follows the copy, free end is offset', () => {
    const { store } = setup();
    store.select([id('A'), id('AC')]);
    const text = copySelection(store);
    expect(pasteClipboard(store, text)).toBe(true);
    const copies = store.selection.map((copy) => must(store.item(copy)));
    const sticky = must(copies.find((item) => item.t === 'sticky'));
    const connector = must(copies.find((item) => item.t === 'connector'));
    expect(connector.c?.['a']).toMatchObject({ i: sticky.id });
    expect(connector.c?.['b']).toEqual({ x: 620, y: 170 });
    // The original connector is untouched.
    expect(store.item(id('AC'))?.c?.['b']).toMatchObject({ i: id('C') });
  });

  it('centres the paste on a point, applying the offset once to the roots', () => {
    const { store } = setup();
    store.select([id('F')]);
    const text = copySelection(store);
    expect(pasteClipboard(store, text, { at: { x: 1000, y: 1000 } })).toBe(true);
    const frame = must(
      store.selection.map((copy) => must(store.item(copy))).find((item) => item.t === 'frame'),
    );
    // The frame is 400 x 300: its centre lands on the point.
    expect(frame.g.slice(0, 2)).toEqual([800, 850]);
  });

  it('pastes into another board of the same document replica set', () => {
    const one = setup();
    const two = makeStore(2, cloneDoc(one.doc));
    one.store.select([id('C')]);
    const text = copySelection(one.store);
    expect(pasteClipboard(two.store, text, { offset: { x: 0, y: 0 } })).toBe(true);
    expect(readAllItems(two.doc)).toHaveLength(readAllItems(one.doc).length + 1);
  });

  it('paste is one undo step and one undo removes it', () => {
    const { store, doc } = setup();
    store.select([id('F')]);
    const text = copySelection(store);
    const before = readAllItems(doc).length;
    pasteClipboard(store, text);
    store.undo();
    expect(readAllItems(doc)).toHaveLength(before);
    store.redo();
    expect(readAllItems(doc)).toHaveLength(before + 3);
  });

  it('rejects text that is not a board payload and writes nothing', () => {
    const { store, doc } = setup();
    const bad = [
      '',
      'not json',
      '{}',
      '[]',
      'null',
      '{"format":"other","version":1,"items":[]}',
      '{"format":"harness-board","version":99,"items":[]}',
      '{"format":"harness-board","version":1,"items":[{"id":"x"}]}',
      '{"format":"harness-board","version":1,"items":[]}',
    ];
    for (const text of bad) {
      let accepted = true;
      const updates = countUpdates(doc, () => {
        accepted = pasteClipboard(store, text);
      });
      expect(accepted).toBe(false);
      expect(updates).toBe(0);
    }
    expect(store.canUndo).toBe(false);
  });
});

describe('cutSelection', () => {
  it('copies and deletes in one transaction; pasting restores', () => {
    const { store, doc } = setup();
    store.select([id('F')]);
    let text = '';
    expect(countTransactions(doc, () => (text = cutSelection(store)))).toBe(1);
    expect(store.item(id('F'))).toBeUndefined();
    expect(store.item(id('A'))).toBeUndefined();
    expect(store.selection).toEqual([]);
    expect(pasteClipboard(store, text, { offset: { x: 0, y: 0 } })).toBe(true);
    const frame = must(
      store.selection.map((copy) => must(store.item(copy))).find((item) => item.t === 'frame'),
    );
    expect(frame.g).toEqual([100, 100, 400, 300, 0, null]);
  });

  it('does nothing without a selection', () => {
    const { store, doc } = setup();
    expect(countTransactions(doc, () => cutSelection(store))).toBe(0);
    expect(cutSelection(store)).toBe('');
    const made = must(createItem(store, 'sticky', { x: 0, y: 0 }));
    expect(store.item(made)).toBeDefined();
  });
});
