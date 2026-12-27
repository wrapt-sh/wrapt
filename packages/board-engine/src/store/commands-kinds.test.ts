import { describe, expect, it } from 'vitest';
import { MAX_TABLE_CHARS, validateItemData } from '../model/item-data.ts';
import {
  addCol,
  addRow,
  createItem,
  createStroke,
  lockItems,
  moveItems,
  removeCol,
  removeRow,
  resizeItem,
  setCell,
  setEmbedPreview,
  setItemData,
  setTags,
  setWidths,
} from './commands.ts';
import { countTransactions, makeStore, must } from './fixtures.ts';
import type { TestStore } from './fixtures.ts';
import type { ItemType } from '../model/types.ts';

function make(t: TestStore, type: ItemType, d?: Record<string, unknown>): string | undefined {
  return createItem(t.store, type, { x: 0, y: 0, frame: null, ...(d ? { d } : {}) });
}

function table(t: TestStore, d?: Record<string, unknown>): string {
  return must(make(t, 'table', d));
}

// Rows of cells written as 'a|b' strings, so the tests need no nested array literals.
function mx(...rows: string[]): string[][] {
  return rows.map((row) => row.split('|'));
}

function cellsOf(t: TestStore, id: string): unknown {
  return t.store.item(id)?.d['cells'];
}

function widthsOf(t: TestStore, id: string): unknown {
  return t.store.item(id)?.d['widths'];
}

function grid(rows: number, cols: number, cell: string): string[][] {
  return Array.from({ length: rows }, () => Array.from({ length: cols }, () => cell));
}

describe('createStroke', () => {
  const path = [
    { x: 10, y: 20 },
    { x: 60, y: 20 },
    { x: 110, y: 70 },
  ];

  it('stores points in the base space of its own box, in one transaction', () => {
    const t = makeStore();
    let id = '';
    const count = countTransactions(t.doc, () => {
      id = must(createStroke(t.store, { points: path, color: 'red', width: 5, frame: null }));
    });
    expect(count).toBe(1);
    const item = must(t.store.item(id));
    expect(item.t).toBe('stroke');
    expect(item.g).toEqual([10, 20, 100, 50, 0, null]);
    expect(item.d).toEqual({ pts: [0, 0, 50, 0, 100, 50], bw: 100, bh: 50 });
    expect(item.s).toEqual({ color: 'red', width: 5 });
  });

  it('uses the default colour and width and clamps the width to 1..24', () => {
    const t = makeStore();
    const a = must(createStroke(t.store, { points: path, frame: null }));
    expect(t.store.item(a)?.s).toEqual({ color: 'ink', width: 3 });
    const b = must(createStroke(t.store, { points: path, width: 99, frame: null }));
    expect(t.store.item(b)?.s['width']).toBe(24);
    const c = must(createStroke(t.store, { points: path, width: 0, frame: null }));
    expect(t.store.item(c)?.s['width']).toBe(1);
  });

  it('simplifies collinear points', () => {
    const t = makeStore();
    const id = must(
      createStroke(t.store, {
        points: [
          { x: 0, y: 0 },
          { x: 5, y: 0 },
          { x: 10, y: 0 },
        ],
        frame: null,
      }),
    );
    expect(t.store.item(id)?.d['pts']).toEqual([0, 0, 10, 0]);
  });

  it('rejects no points, more than 1000 points and a point that is not finite', () => {
    const t = makeStore();
    expect(createStroke(t.store, { points: [] })).toBeUndefined();
    const many = Array.from({ length: 1001 }, (_, index) => ({ x: index, y: (index % 2) * 10 }));
    expect(createStroke(t.store, { points: many })).toBeUndefined();
    expect(createStroke(t.store, { points: [{ x: Number.NaN, y: 0 }] })).toBeUndefined();
    expect(t.store.sortedItems()).toHaveLength(0);
  });

  it('accepts exactly 1000 points', () => {
    const t = makeStore();
    const points = Array.from({ length: 1000 }, (_, index) => ({ x: index, y: (index % 2) * 10 }));
    const id = must(createStroke(t.store, { points, frame: null }));
    expect(t.store.item(id)?.d['pts']).toHaveLength(2000);
  });

  it('simplifies harder when a huge area would pass the 16,000 character limit', () => {
    const t = makeStore();
    const points = Array.from({ length: 1000 }, (_, index) => ({
      x: index * 100_000,
      y: index * 100_000 + (index % 2) * 10,
    }));
    const id = must(createStroke(t.store, { points, frame: null }));
    const item = must(t.store.item(id));
    expect(validateItemData('stroke', item.s, item.d)).toEqual([]);
    expect((item.d['pts'] as number[]).length).toBeLessThan(2000);
    expect((item.d['pts'] as number[]).length).toBeGreaterThanOrEqual(4);
  });

  it('is one undo step', () => {
    const t = makeStore();
    createStroke(t.store, { points: path });
    expect(t.store.undo()).toBe(true);
    expect(t.store.sortedItems()).toHaveLength(0);
  });

  it('resizing writes only the geometry', () => {
    const t = makeStore();
    const id = must(createStroke(t.store, { points: path, frame: null }));
    const before = must(t.store.item(id));
    expect(resizeItem(t.store, id, { x: 10, y: 20, w: 300, h: 200 })).toBe(true);
    const after = must(t.store.item(id));
    expect(after.g).toEqual([10, 20, 300, 200, 0, null]);
    expect(after.d).toEqual(before.d);
    expect(after.s).toEqual(before.s);
  });
});

describe('createItem data limits and defaults', () => {
  it('creates a 3 x 3 table with a header by default', () => {
    const t = makeStore();
    const id = table(t);
    expect(cellsOf(t, id)).toEqual(grid(3, 3, ''));
    expect(t.store.item(id)?.s).toEqual({ header: true });
    expect(t.store.item(id)?.g).toEqual([0, 0, 320, 160, 0, null]);
  });

  it('gives each table its own cells (no shared default)', () => {
    const t = makeStore();
    const a = table(t);
    const b = table(t);
    setCell(t.store, a, 0, 0, 'x');
    expect(cellsOf(t, b)).toEqual(grid(3, 3, ''));
  });

  it('refuses data that breaks the per-kind rules or the 16,000 character cap', () => {
    const t = makeStore();
    expect(make(t, 'table', { cells: mx('a', 'b|c') })).toBeUndefined();
    expect(make(t, 'embed', { url: 'javascript:alert(1)' })).toBeUndefined();
    expect(make(t, 'sticky', { blob: 'x'.repeat(16_000) })).toBeUndefined();
    expect(t.store.sortedItems()).toHaveLength(0);
  });

  it('setItemData refuses a result over the rules and keeps the item as it was', () => {
    const t = makeStore();
    const id = must(make(t, 'embed', { url: 'https://docs.example' }));
    expect(setItemData(t.store, [id], { url: 'file:///etc/passwd' })).toEqual([]);
    expect(t.store.item(id)?.d['url']).toBe('https://docs.example');
    expect(setItemData(t.store, [id], { url: 'https://other.example' })).toEqual([id]);
    expect(t.store.item(id)?.d['url']).toBe('https://other.example');
    const sticky = must(make(t, 'sticky'));
    expect(setItemData(t.store, [sticky], { blob: 'x'.repeat(16_000) })).toEqual([]);
  });
});

describe('table commands', () => {
  it('sets a cell as one undo step and keeps the table rectangular', () => {
    const t = makeStore();
    const id = table(t);
    let ok = false;
    const count = countTransactions(t.doc, () => {
      ok = setCell(t.store, id, 1, 2, 'hi');
    });
    expect(ok).toBe(true);
    expect(count).toBe(1);
    const expected = grid(3, 3, '');
    must(expected[1])[2] = 'hi';
    expect(cellsOf(t, id)).toEqual(expected);
    expect(t.store.undo()).toBe(true);
    expect(cellsOf(t, id)).toEqual(grid(3, 3, ''));
    expect(t.store.redo()).toBe(true);
    expect(cellsOf(t, id)).toEqual(expected);
  });

  it('refuses a cell out of range, too long, in a locked table or in another kind', () => {
    const t = makeStore();
    const id = table(t);
    expect(setCell(t.store, id, 3, 0, 'x')).toBe(false);
    expect(setCell(t.store, id, 0, -1, 'x')).toBe(false);
    expect(setCell(t.store, id, 0.5, 0, 'x')).toBe(false);
    expect(setCell(t.store, id, 0, 0, 'x'.repeat(501))).toBe(false);
    expect(setCell(t.store, id, 0, 0, 'x'.repeat(500))).toBe(true);
    expect(setCell(t.store, id, 0, 0, 'x'.repeat(500))).toBe(false); // no change
    lockItems(t.store, [id]);
    expect(setCell(t.store, id, 1, 1, 'x')).toBe(false);
    const sticky = must(createItem(t.store, 'sticky', { x: 0, y: 0 }));
    expect(setCell(t.store, sticky, 0, 0, 'x')).toBe(false);
    expect(setCell(t.store, 'nothere0001', 0, 0, 'x')).toBe(false);
  });

  it('keeps all cells within 8000 characters', () => {
    const t = makeStore();
    const id = table(t, { cells: grid(20, 20, 'x'.repeat(20)) });
    expect(MAX_TABLE_CHARS).toBe(8000);
    expect(setCell(t.store, id, 0, 0, 'y'.repeat(21))).toBe(false);
    expect(setCell(t.store, id, 0, 0, 'y'.repeat(20))).toBe(true);
    expect(setCell(t.store, id, 0, 0, 'y'.repeat(19))).toBe(true);
    expect(setCell(t.store, id, 0, 1, 'y'.repeat(22))).toBe(false);
  });

  it('counts a cell in code points, so 300 emoji fit and 501 do not', () => {
    const t = makeStore();
    const id = table(t, { cells: mx('a|b') });
    expect(setCell(t.store, id, 0, 0, '\u{1F600}'.repeat(300))).toBe(true);
    expect(setCell(t.store, id, 0, 1, '\u{1F600}'.repeat(501))).toBe(false);
  });

  it('keeps a 24-emoji tag whole and trims 25 to 24', () => {
    const t = makeStore();
    const id = must(make(t, 'sticky'));
    setTags(t.store, [id], ['\u{1F600}'.repeat(24)]);
    expect(t.store.item(id)?.d['tags']).toEqual(['\u{1F600}'.repeat(24)]);
    setTags(t.store, [id], ['\u{1F600}'.repeat(25)]);
    expect(t.store.item(id)?.d['tags']).toEqual(['\u{1F600}'.repeat(24)]);
  });

  it('adds rows and columns at an index or at the end, up to 20 each', () => {
    const t = makeStore();
    const id = table(t, { cells: mx('a|b', 'c|d') });
    expect(addRow(t.store, id)).toBe(true);
    expect(cellsOf(t, id)).toEqual(mx('a|b', 'c|d', '|'));
    expect(addRow(t.store, id, 1)).toBe(true);
    expect(cellsOf(t, id)).toEqual(mx('a|b', '|', 'c|d', '|'));
    expect(addCol(t.store, id, 1)).toBe(true);
    expect(cellsOf(t, id)).toEqual(mx('a||b', '||', 'c||d', '||'));
    expect(addCol(t.store, id)).toBe(true);
    expect(cellsOf(t, id)).toEqual(mx('a||b|', '|||', 'c||d|', '|||'));
    for (let rows = 4; rows < 20; rows += 1) expect(addRow(t.store, id)).toBe(true);
    expect(addRow(t.store, id)).toBe(false);
    for (let cols = 4; cols < 20; cols += 1) expect(addCol(t.store, id)).toBe(true);
    expect(addCol(t.store, id)).toBe(false);
    const cells = cellsOf(t, id) as string[][];
    expect(cells).toHaveLength(20);
    expect(cells.every((row) => row.length === 20)).toBe(true);
  });

  it('removes rows and columns but never the last one', () => {
    const t = makeStore();
    const id = table(t, { cells: mx('a|b|c', 'd|e|f') });
    expect(removeRow(t.store, id, 0)).toBe(true);
    expect(cellsOf(t, id)).toEqual(mx('d|e|f'));
    expect(removeRow(t.store, id, 0)).toBe(false);
    expect(removeCol(t.store, id, 1)).toBe(true);
    expect(cellsOf(t, id)).toEqual(mx('d|f'));
    expect(removeCol(t.store, id, 5)).toBe(false);
    expect(removeCol(t.store, id, 0)).toBe(true);
    expect(removeCol(t.store, id, 0)).toBe(false);
    expect(cellsOf(t, id)).toEqual(mx('f'));
  });

  it('keeps the widths in step with the columns', () => {
    const t = makeStore();
    const id = table(t, { cells: grid(2, 3, ''), widths: [100, 200, 300] });
    expect(addCol(t.store, id, 1)).toBe(true);
    expect(widthsOf(t, id)).toEqual([100, 200, 200, 300]);
    expect(removeCol(t.store, id, 0)).toBe(true);
    expect(widthsOf(t, id)).toEqual([200, 200, 300]);
    expect(addCol(t.store, id)).toBe(true);
    expect(widthsOf(t, id)).toEqual([200, 200, 300, 233]);
    expect(addRow(t.store, id)).toBe(true);
    expect(widthsOf(t, id)).toEqual([200, 200, 300, 233]);
  });

  it('sets the widths, padded or cut to the column count, as one undo step', () => {
    const t = makeStore();
    const id = table(t);
    expect(widthsOf(t, id)).toBeUndefined();
    expect(setWidths(t.store, id, [50, 60])).toBe(true);
    expect(widthsOf(t, id)).toEqual([50, 60, 55]);
    expect(setWidths(t.store, id, [50, 60, 55])).toBe(false);
    expect(setWidths(t.store, id, [10, 500, 80, 90])).toBe(true);
    expect(widthsOf(t, id)).toEqual([24, 500, 80]);
    expect(setWidths(t.store, id, [Number.NaN])).toBe(false);
    expect(t.store.undo()).toBe(true);
    expect(widthsOf(t, id)).toEqual([50, 60, 55]);
  });

  it('makes each command its own undo step, even in the same millisecond', () => {
    const t = makeStore();
    const id = table(t);
    t.store.gestureEnd();
    const start = cellsOf(t, id);
    addRow(t.store, id);
    addCol(t.store, id);
    setCell(t.store, id, 0, 0, 'z');
    removeRow(t.store, id, 3);
    const states = [cellsOf(t, id)];
    for (let step = 0; step < 4; step += 1) {
      expect(t.store.undo()).toBe(true);
      states.push(cellsOf(t, id));
    }
    expect(states[4]).toEqual(start);
    expect(new Set(states.map((state) => JSON.stringify(state))).size).toBe(5);
    // The next undo takes back the creation of the table itself.
    expect(t.store.undo()).toBe(true);
    expect(t.store.item(id)).toBeUndefined();
  });

  it('survives any sequence of commands as a rectangle', () => {
    const t = makeStore();
    const id = table(t);
    const ops: ((i: number) => unknown)[] = [
      (i) => addRow(t.store, id, i % 5),
      (i) => addCol(t.store, id, i % 4),
      (i) => removeRow(t.store, id, i % 3),
      (i) => removeCol(t.store, id, i % 2),
      (i) => setCell(t.store, id, i % 3, i % 2, `v${i}`),
    ];
    for (let i = 0; i < 60; i += 1) {
      ops[(i * 7) % ops.length]?.(i);
      const cells = cellsOf(t, id) as string[][];
      const width = must(cells[0]).length;
      expect(cells.length).toBeGreaterThanOrEqual(1);
      expect(width).toBeGreaterThanOrEqual(1);
      expect(cells.every((row) => row.length === width)).toBe(true);
    }
  });

  it('keeps the geometry when a column is added (the painter spreads the columns)', () => {
    const t = makeStore();
    const id = table(t);
    addCol(t.store, id);
    expect(t.store.item(id)?.g).toEqual([0, 0, 320, 160, 0, null]);
  });

  it('is not moved by a data command but follows moveItems', () => {
    const t = makeStore();
    const id = table(t);
    moveItems(t.store, [id], 10, 5);
    addRow(t.store, id);
    expect(t.store.item(id)?.g).toEqual([10, 5, 320, 160, 0, null]);
  });
});

describe('setTags', () => {
  it('dedupes, trims and caps, in one undo step', () => {
    const t = makeStore();
    const id = must(createItem(t.store, 'sticky', { x: 0, y: 0 }));
    t.store.gestureEnd();
    let changed: string[] = [];
    const count = countTransactions(t.doc, () => {
      changed = setTags(t.store, [id], ['  a ', 'A', 'b', '', 'c'.repeat(30)]);
    });
    expect(changed).toEqual([id]);
    expect(count).toBe(1);
    expect(t.store.item(id)?.d['tags']).toEqual(['a', 'b', 'c'.repeat(24)]);
    expect(t.store.undo()).toBe(true);
    expect(t.store.item(id)?.d['tags']).toBeUndefined();
  });

  it('keeps at most ten tags', () => {
    const t = makeStore();
    const id = must(createItem(t.store, 'sticky', { x: 0, y: 0 }));
    const tags = Array.from({ length: 15 }, (_, index) => `tag${index}`);
    setTags(t.store, [id], tags);
    expect(t.store.item(id)?.d['tags']).toHaveLength(10);
  });

  it('removes d.tags for an empty list and reports no change when nothing changes', () => {
    const t = makeStore();
    const id = must(createItem(t.store, 'sticky', { x: 0, y: 0 }));
    expect(setTags(t.store, [id], [])).toEqual([]);
    expect(setTags(t.store, [id], ['x'])).toEqual([id]);
    expect(setTags(t.store, [id], ['X'])).toEqual([id]);
    expect(setTags(t.store, [id], ['X'])).toEqual([]);
    expect(setTags(t.store, [id], [' '])).toEqual([id]);
    expect('tags' in (t.store.item(id)?.d ?? {})).toBe(false);
  });

  it('tags several items of any kind at once and skips missing ids', () => {
    const t = makeStore();
    const a = must(createItem(t.store, 'sticky', { x: 0, y: 0 }));
    const b = table(t);
    const c = must(createStroke(t.store, { points: [{ x: 0, y: 0 }] }));
    expect(setTags(t.store, [a, b, c, a, 'nothere0001'], ['x'])).toEqual([a, b, c]);
    for (const id of [a, b, c]) expect(t.store.item(id)?.d['tags']).toEqual(['x']);
  });

  it('skips an item that would pass the 16,000 character cap', () => {
    const t = makeStore();
    const id = must(make(t, 'sticky', { blob: 'x'.repeat(15_900) }));
    const letters = 'abcdefghij';
    const tags = Array.from(letters, (letter) => letter.repeat(24));
    expect(setTags(t.store, [id], tags)).toEqual([]);
    expect(t.store.item(id)?.d['tags']).toBeUndefined();
  });
});

describe('setEmbedPreview', () => {
  function embed(t: TestStore): string {
    return must(make(t, 'embed', { url: 'https://docs.example/page' }));
  }

  it('stores the preview trimmed and cut to the limits, as one undo step', () => {
    const t = makeStore();
    const id = embed(t);
    t.store.gestureEnd();
    let ok = false;
    const count = countTransactions(t.doc, () => {
      ok = setEmbedPreview(t.store, id, {
        title: '  Docs  ',
        description: 'x'.repeat(600),
        site: 'docs.example',
      });
    });
    expect(ok).toBe(true);
    expect(count).toBe(1);
    const d = must(t.store.item(id)).d;
    expect(d['title']).toBe('Docs');
    expect(d['description']).toBe('x'.repeat(500));
    expect(d['site']).toBe('docs.example');
    expect(d['url']).toBe('https://docs.example/page');
    expect(t.store.undo()).toBe(true);
    expect(t.store.item(id)?.d).toEqual({ url: 'https://docs.example/page' });
  });

  it('replaces the url with an http or https one and refuses other schemes', () => {
    const t = makeStore();
    const id = embed(t);
    expect(setEmbedPreview(t.store, id, { url: 'javascript:alert(1)' })).toBe(false);
    expect(setEmbedPreview(t.store, id, { url: 'file:///etc/passwd' })).toBe(false);
    expect(t.store.item(id)?.d['url']).toBe('https://docs.example/page');
    expect(setEmbedPreview(t.store, id, { url: 'http://other.example/x' })).toBe(true);
    expect(t.store.item(id)?.d['url']).toBe('http://other.example/x');
  });

  it('removes a field given as an empty string', () => {
    const t = makeStore();
    const id = embed(t);
    setEmbedPreview(t.store, id, { title: 'Docs' });
    expect(setEmbedPreview(t.store, id, { title: '  ' })).toBe(true);
    expect('title' in must(t.store.item(id)).d).toBe(false);
  });

  it('refuses another kind, a locked embed, a missing item and an empty preview', () => {
    const t = makeStore();
    const id = embed(t);
    const sticky = must(createItem(t.store, 'sticky', { x: 0, y: 0 }));
    expect(setEmbedPreview(t.store, sticky, { title: 'x' })).toBe(false);
    expect(setEmbedPreview(t.store, 'nothere0001', { title: 'x' })).toBe(false);
    expect(setEmbedPreview(t.store, id, {})).toBe(false);
    lockItems(t.store, [id]);
    expect(setEmbedPreview(t.store, id, { title: 'x' })).toBe(false);
  });
});
