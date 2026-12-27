import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { makeItem } from '../testing/index.ts';
import { LOCAL_ORIGIN, createBoardDoc, getItems } from './doc.ts';
import {
  addItem,
  indexById,
  readAllItems,
  readItem,
  reparent,
  resolveWorldRect,
  setData,
  setGeometry,
  setLock,
  setPresentationRank,
  setStyle,
  setUpdatedAt,
  setZ,
} from './items.ts';

const id = (name: string): string => name.padEnd(12, '_');

function itemMap(doc: Y.Doc, itemId: string): Y.Map<unknown> {
  const map = getItems(doc).get(itemId);
  if (!map) throw new Error(`no item ${itemId}`);
  return map;
}

describe('addItem and readItem', () => {
  it('builds the Y.Map with t, g, z, s, d, tx, by, ts, up', () => {
    const doc = createBoardDoc();
    addItem(
      doc,
      makeItem({ id: id('s1'), text: 'hello', s: { fill: 'yellow' }, d: { n: 3 }, ts: 50 }),
    );
    const map = itemMap(doc, id('s1'));
    expect([...map.keys()].sort()).toEqual(['by', 'd', 'g', 's', 't', 'ts', 'tx', 'up', 'z']);
    expect(map.get('s')).toBeInstanceOf(Y.Map);
    expect(map.get('d')).toBeInstanceOf(Y.Map);
    expect(map.get('tx')).toBeInstanceOf(Y.XmlFragment);
    expect(readItem(doc, id('s1'))).toEqual({
      id: id('s1'),
      t: 'sticky',
      g: [0, 0, 100, 100, 0, null],
      z: 'a0',
      lock: false,
      s: { fill: 'yellow' },
      d: { n: 3 },
      c: null,
      by: 'user:00000000-0000-7000-8000-000000000001',
      ts: 50,
      up: 50,
      pr: null,
      text: 'hello',
    });
  });

  it('gives connectors a c map and non-text types no tx', () => {
    const doc = createBoardDoc();
    addItem(
      doc,
      makeItem({
        id: id('c1'),
        t: 'connector',
        c: { a: { x: 1, y: 2 }, b: { i: id('s1'), s: 'auto', o: 0.5, pt: [3, 4] }, shape: 'elbow' },
      }),
    );
    addItem(doc, makeItem({ id: id('f1'), t: 'frame', pr: 'a0', lock: true }));
    expect(itemMap(doc, id('c1')).get('c')).toBeInstanceOf(Y.Map);
    expect(itemMap(doc, id('c1')).has('tx')).toBe(false);
    expect(itemMap(doc, id('f1')).has('tx')).toBe(false);
    expect(readItem(doc, id('c1'))?.c).toEqual({
      a: { x: 1, y: 2 },
      b: { i: id('s1'), s: 'auto', o: 0.5, pt: [3, 4] },
      shape: 'elbow',
    });
    expect(readItem(doc, id('f1'))).toMatchObject({ lock: true, pr: 'a0' });
  });

  it('rejects invalid and duplicate ids', () => {
    const doc = createBoardDoc();
    expect(() => addItem(doc, makeItem({ id: 'short' }))).toThrow();
    addItem(doc, makeItem({ id: id('a') }));
    expect(() => addItem(doc, makeItem({ id: id('a') }))).toThrow();
  });

  it('generates an id when none is given', () => {
    const doc = createBoardDoc();
    const spec = makeItem();
    delete spec.id;
    const created = addItem(doc, spec);
    expect(readItem(doc, created)?.id).toBe(created);
  });

  it('writes with the local origin by default and the given origin otherwise', () => {
    const doc = createBoardDoc();
    const origins: unknown[] = [];
    doc.on('afterTransaction', (transaction: Y.Transaction) => origins.push(transaction.origin));
    addItem(doc, makeItem({ id: id('a') }));
    setZ(doc, id('a'), 'a1', 'custom');
    expect(origins).toEqual([LOCAL_ORIGIN, 'custom']);
  });

  it('reads all items in (z, id) order and ignores unknown types', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('b'), z: 'a1' }));
    addItem(doc, makeItem({ id: id('a'), z: 'a1' }));
    addItem(doc, makeItem({ id: id('c'), z: 'a0' }));
    const future = new Y.Map<unknown>();
    getItems(doc).set(id('x'), future);
    future.set('t', 'hologram');
    expect(readAllItems(doc).map((item) => item.id)).toEqual([id('c'), id('a'), id('b')]);
    expect(readItem(doc, id('x'))).toBeUndefined();
    expect(readItem(doc, id('missing'))).toBeUndefined();
  });
});

describe('mutators', () => {
  it('replaces g atomically: one transaction, one key event', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('a') }));
    const events: string[][] = [];
    itemMap(doc, id('a')).observe((event) => events.push(Array.from<string>(event.keysChanged)));
    let transactions = 0;
    doc.on('afterTransaction', () => {
      transactions += 1;
    });
    expect(setGeometry(doc, id('a'), [5, 6, 7, 8, 9, id('frame')])).toBe(true);
    expect(events).toEqual([['g']]);
    expect(transactions).toBe(1);
    expect(readItem(doc, id('a'))?.g).toEqual([5, 6, 7, 8, 9, id('frame')]);
  });

  it('copies the geometry it is given', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('a') }));
    const g: [number, number, number, number, number, string | null] = [1, 2, 3, 4, 5, null];
    setGeometry(doc, id('a'), g);
    g[0] = 99;
    expect(readItem(doc, id('a'))?.g[0]).toBe(1);
  });

  it('returns false for a missing item', () => {
    const doc = createBoardDoc();
    expect(setGeometry(doc, id('nope'), [0, 0, 1, 1, 0, null])).toBe(false);
    expect(setStyle(doc, id('nope'), {})).toBe(false);
    expect(setData(doc, id('nope'), {})).toBe(false);
    expect(setZ(doc, id('nope'), 'a0')).toBe(false);
    expect(setLock(doc, id('nope'), true)).toBe(false);
    expect(setPresentationRank(doc, id('nope'), 'a0')).toBe(false);
    expect(setUpdatedAt(doc, id('nope'), 1)).toBe(false);
  });

  it('merges style and data patches and removes keys set to undefined', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('a'), s: { fill: 'yellow', fs: 14 }, d: { n: 1 } }));
    setStyle(doc, id('a'), { fill: 'pink', fs: undefined, align: 'center' });
    setData(doc, id('a'), { link: 'https://example.com/x' });
    expect(readItem(doc, id('a'))).toMatchObject({
      s: { fill: 'pink', align: 'center' },
      d: { n: 1, link: 'https://example.com/x' },
    });
    expect(readItem(doc, id('a'))?.s).not.toHaveProperty('fs');
  });

  it('sets z, lock, presentation rank and updated time', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('a'), ts: 10 }));
    setZ(doc, id('a'), 'a5');
    setLock(doc, id('a'), true);
    setPresentationRank(doc, id('a'), 'a3');
    setUpdatedAt(doc, id('a'), 99);
    expect(readItem(doc, id('a'))).toMatchObject({ z: 'a5', lock: true, pr: 'a3', up: 99, ts: 10 });
    setLock(doc, id('a'), false);
    setPresentationRank(doc, id('a'), null);
    expect(readItem(doc, id('a'))).toMatchObject({ lock: false, pr: null });
    expect(itemMap(doc, id('a')).has('lock')).toBe(false);
    expect(itemMap(doc, id('a')).has('pr')).toBe(false);
  });

  it('keeps unknown keys on the item and in its maps', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('a'), s: { custom: 1 } }));
    const map = itemMap(doc, id('a'));
    map.set('future', { keep: ['me'] });
    const style = map.get('s');
    if (!(style instanceof Y.Map)) throw new Error('no style map');
    style.set('futureStyle', 'x');
    setGeometry(doc, id('a'), [1, 1, 1, 1, 0, null]);
    setStyle(doc, id('a'), { fill: 'red' });
    setData(doc, id('a'), { n: 2 });
    setZ(doc, id('a'), 'a2');
    setLock(doc, id('a'), true);
    setPresentationRank(doc, id('a'), 'a1');
    expect(map.get('future')).toEqual({ keep: ['me'] });
    expect(readItem(doc, id('a'))?.s).toEqual({ custom: 1, futureStyle: 'x', fill: 'red' });
  });
});

describe('frames', () => {
  function frameBoard(): Y.Doc {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('frame1'), t: 'frame', g: [100, 200, 400, 300, 0, null] }));
    addItem(doc, makeItem({ id: id('frame2'), t: 'frame', g: [-50, 0, 400, 300, 0, null] }));
    addItem(doc, makeItem({ id: id('child'), g: [10, 20, 50, 60, 30, id('frame1')] }));
    addItem(doc, makeItem({ id: id('root'), g: [7, 8, 9, 10, 0, null] }));
    return doc;
  }

  it('resolves frame-relative coordinates to world coordinates', () => {
    const doc = frameBoard();
    const items = indexById(readAllItems(doc));
    expect(resolveWorldRect(items, id('child'))).toEqual({ x: 110, y: 220, w: 50, h: 60, r: 30 });
    expect(resolveWorldRect(items, id('root'))).toEqual({ x: 7, y: 8, w: 9, h: 10, r: 0 });
    expect(resolveWorldRect(items, id('missing'))).toBeUndefined();
  });

  it('reads a child of a missing frame as world coordinates', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('child'), g: [10, 20, 5, 5, 0, id('gone')] }));
    expect(resolveWorldRect(indexById(readAllItems(doc)), id('child'))).toMatchObject({
      x: 10,
      y: 20,
    });
  });

  it('reparent keeps the world position, in one atomic write', () => {
    const doc = frameBoard();
    const worldBefore = resolveWorldRect(indexById(readAllItems(doc)), id('child'));
    const events: string[][] = [];
    itemMap(doc, id('child')).observe((event) =>
      events.push(Array.from<string>(event.keysChanged)),
    );
    expect(reparent(doc, id('child'), null)).toBe(true);
    expect(events).toEqual([['g']]);
    expect(readItem(doc, id('child'))?.g).toEqual([110, 220, 50, 60, 30, null]);
    expect(reparent(doc, id('child'), id('frame2'))).toBe(true);
    expect(readItem(doc, id('child'))?.g).toEqual([160, 220, 50, 60, 30, id('frame2')]);
    expect(resolveWorldRect(indexById(readAllItems(doc)), id('child'))).toEqual(worldBefore);
    expect(reparent(doc, id('child'), id('frame1'))).toBe(true);
    expect(readItem(doc, id('child'))?.g).toEqual([10, 20, 50, 60, 30, id('frame1')]);
  });

  it('refuses to nest frames or use a missing target', () => {
    const doc = frameBoard();
    expect(reparent(doc, id('frame1'), id('frame2'))).toBe(false);
    expect(reparent(doc, id('root'), id('child'))).toBe(false);
    expect(reparent(doc, id('root'), id('missing'))).toBe(false);
    expect(reparent(doc, id('missing'), null)).toBe(false);
    expect(readItem(doc, id('root'))?.g).toEqual([7, 8, 9, 10, 0, null]);
  });

  it('lets a frame be reparented to null (no-op position)', () => {
    const doc = frameBoard();
    expect(reparent(doc, id('frame1'), null)).toBe(true);
    expect(readItem(doc, id('frame1'))?.g).toEqual([100, 200, 400, 300, 0, null]);
  });
});
