import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { createBoardDoc } from './model/doc.ts';
import { cellsError } from './model/item-data.ts';
import { addItem, readItem } from './model/items.ts';
import {
  addCol,
  addRow,
  moveItems,
  removeCol,
  resizeItem,
  setCell,
  setEmbedPreview,
  setTags,
} from './store/commands.ts';
import { cloneDoc, id, makeStore, must } from './store/fixtures.ts';
import type { TestStore } from './store/fixtures.ts';
import { connectPeers, itemsJSON, makeItem } from './testing/index.ts';

/*
 * Two-replica convergence for the V1 item kinds: each peer edits its own
 * replica with the real commands while disconnected, then the replicas sync. Every scenario asserts
 * identical replicas and the outcome the data conventions promise.
 */

const SETUP = 'setup';
const STROKE = id('S');
const TABLE = id('T');
const EMBED = id('E');

function baseBoard(): Y.Doc {
  const doc = createBoardDoc();
  addItem(
    doc,
    makeItem({
      id: STROKE,
      t: 'stroke',
      g: [0, 0, 100, 50, 0, null],
      z: 'a0',
      s: { color: 'ink', width: 3 },
      d: { pts: [0, 0, 50, 25, 100, 50], bw: 100, bh: 50 },
    }),
    SETUP,
  );
  addItem(
    doc,
    makeItem({
      id: TABLE,
      t: 'table',
      g: [200, 0, 320, 160, 0, null],
      z: 'a1',
      s: { header: true },
      d: {
        cells: [
          ['a', 'b'],
          ['c', 'd'],
        ],
        widths: [100, 100],
      },
    }),
    SETUP,
  );
  addItem(
    doc,
    makeItem({
      id: EMBED,
      t: 'embed',
      g: [600, 0, 320, 200, 0, null],
      z: 'a2',
      d: { url: 'https://docs.example/page' },
    }),
    SETUP,
  );
  return doc;
}

function peers(): [TestStore, TestStore] {
  const first = baseBoard();
  const second = cloneDoc(first);
  return [makeStore(1, first), makeStore(2, second)];
}

function sync(a: TestStore, b: TestStore): void {
  connectPeers(a.doc, b.doc);
  expect(itemsJSON(a.doc)).toEqual(itemsJSON(b.doc));
}

function cellsOf(t: TestStore): unknown {
  return readItem(t.doc, TABLE)?.d['cells'];
}

describe('stroke convergence', () => {
  it('a move against a resize leaves one consistent geometry and untouched points', () => {
    const [a, b] = peers();
    const points = readItem(a.doc, STROKE)?.d;
    moveItems(a.store, [STROKE], 50, 0);
    resizeItem(b.store, STROKE, { x: 0, y: 0, w: 300, h: 200 });
    const moved = readItem(a.doc, STROKE)?.g;
    const resized = readItem(b.doc, STROKE)?.g;
    sync(a, b);
    const merged = must(readItem(a.doc, STROKE));
    // The geometry is one atomic value: exactly one of the two writes wins, never a mix.
    expect([moved, resized]).toContainEqual(merged.g);
    expect(merged.d).toEqual(points);
    expect(merged.g[2] === 100 || merged.g[2] === 300).toBe(true);
    expect(merged.g[3]).toBe(merged.g[2] === 300 ? 200 : 50);
  });

  it('two resizes converge on one size', () => {
    const [a, b] = peers();
    resizeItem(a.store, STROKE, { x: 0, y: 0, w: 150, h: 75 });
    resizeItem(b.store, STROKE, { x: 0, y: 0, w: 400, h: 100 });
    sync(a, b);
    const merged = must(readItem(a.doc, STROKE));
    expect([150, 400]).toContain(merged.g[2]);
    expect(merged.g[3]).toBe(merged.g[2] === 150 ? 75 : 100);
    expect(merged.d['pts']).toEqual([0, 0, 50, 25, 100, 50]);
  });
});

describe('table convergence', () => {
  function expectOneOf(merged: unknown, ...outcomes: unknown[]): void {
    expect(outcomes).toContainEqual(merged);
    expect(cellsError(merged)).toBeUndefined();
  }

  it('a row added against a column added keeps one rectangular table', () => {
    const [a, b] = peers();
    addRow(a.store, TABLE);
    addCol(b.store, TABLE);
    const withRow = cellsOf(a);
    const withCol = cellsOf(b);
    sync(a, b);
    expectOneOf(cellsOf(a), withRow, withCol);
  });

  it('a row added against a column removed keeps one rectangular table', () => {
    const [a, b] = peers();
    addRow(a.store, TABLE, 0);
    removeCol(b.store, TABLE, 0);
    const withRow = cellsOf(a);
    const withoutCol = cellsOf(b);
    sync(a, b);
    expectOneOf(cellsOf(a), withRow, withoutCol);
  });

  it('a structure change against a cell edit keeps one rectangular table', () => {
    const [a, b] = peers();
    addRow(a.store, TABLE);
    setCell(b.store, TABLE, 0, 0, 'edited');
    const structure = cellsOf(a);
    const edit = cellsOf(b);
    sync(a, b);
    expectOneOf(cellsOf(a), structure, edit);
  });

  it('two edits of different cells keep one of them and a rectangular table', () => {
    const [a, b] = peers();
    setCell(a.store, TABLE, 0, 0, 'left');
    setCell(b.store, TABLE, 1, 1, 'right');
    const left = cellsOf(a);
    const right = cellsOf(b);
    sync(a, b);
    expectOneOf(cellsOf(a), left, right);
  });

  it('keeps independent keys: tags survive a concurrent cell edit', () => {
    const [a, b] = peers();
    setTags(a.store, [TABLE], ['q4', 'pricing']);
    setCell(b.store, TABLE, 0, 1, 'price');
    sync(a, b);
    const merged = must(readItem(a.doc, TABLE));
    expect(merged.d['tags']).toEqual(['q4', 'pricing']);
    expect(must((merged.d['cells'] as string[][])[0])[1]).toBe('price');
  });

  it('undo of a table command by one peer leaves the edit of the other peer alone', () => {
    const [a, b] = peers();
    a.store.gestureEnd();
    addRow(a.store, TABLE);
    sync(a, b);
    setTags(b.store, [TABLE], ['mine']);
    sync(a, b);
    expect(a.store.undo()).toBe(true);
    sync(a, b);
    const merged = must(readItem(a.doc, TABLE));
    expect(merged.d['tags']).toEqual(['mine']);
    expect(merged.d['cells']).toEqual([
      ['a', 'b'],
      ['c', 'd'],
    ]);
  });
});

describe('embed convergence', () => {
  it('preview fields written on two replicas all survive', () => {
    const [a, b] = peers();
    setEmbedPreview(a.store, EMBED, { title: 'Docs home' });
    setEmbedPreview(b.store, EMBED, { description: 'Where the docs live', site: 'Docs' });
    sync(a, b);
    expect(must(readItem(a.doc, EMBED)).d).toEqual({
      url: 'https://docs.example/page',
      title: 'Docs home',
      description: 'Where the docs live',
      site: 'Docs',
    });
  });
});
