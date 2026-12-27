import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { createBoardDoc, getItems } from '../model/doc.ts';
import { deleteItems } from '../model/delete.ts';
import { addItem, reparent, setGeometry, setStyle } from '../model/items.ts';
import type { Geometry } from '../model/types.ts';
import { createRng, makeItem } from '../testing/index.ts';
import { setPlainText } from '../model/text.ts';
import { BoardIndex } from './board-index.ts';
import type { IndexEntry, RouteBounds } from './board-index.ts';

const WORLD = { x: -1e6, y: -1e6, w: 2e6, h: 2e6 };

function boxes(index: BoardIndex): Map<string, string> {
  const result = new Map<string, string>();
  for (const entry of index.search(WORLD)) {
    const round = (n: number): number => Math.round(n * 1e6) / 1e6;
    result.set(
      entry.id,
      `${entry.kind}:${round(entry.minX)},${round(entry.minY)},${round(entry.maxX)},${round(entry.maxY)}`,
    );
  }
  return result;
}

// The incremental index must always equal an index built from scratch on the same document.
function expectSameAsFresh(doc: Y.Doc, index: BoardIndex): void {
  const fresh = new BoardIndex(doc);
  try {
    expect(boxes(index)).toEqual(boxes(fresh));
    expect(index.size).toBe(fresh.size);
  } finally {
    fresh.dispose();
  }
}

function box(entry: IndexEntry | undefined): number[] | undefined {
  return entry ? [entry.minX, entry.minY, entry.maxX, entry.maxY] : undefined;
}

function sticky(id: string, g: Geometry, z = 'a0'): ReturnType<typeof makeItem> {
  return makeItem({ id, g, z });
}

function connector(
  id: string,
  a: Record<string, unknown>,
  b: Record<string, unknown>,
  z = 'a9',
): ReturnType<typeof makeItem> {
  return makeItem({
    id,
    t: 'connector',
    g: [0, 0, 0, 0, 0, null],
    z,
    c: { a, b, shape: 'straight' },
  });
}

function ids(index: BoardIndex, rect: { x: number; y: number; w: number; h: number }): string[] {
  return index
    .search(rect)
    .map((entry) => entry.id)
    .sort();
}

describe('BoardIndex build', () => {
  it('indexes items by their rotated world box and frame children in world space', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('plain0000001', [10, 20, 100, 50, 0, null]));
    addItem(doc, sticky('turned000001', [0, 200, 100, 50, 90, null]));
    addItem(doc, makeItem({ id: 'frame0000001', t: 'frame', g: [500, 500, 400, 300, 0, null] }));
    addItem(doc, sticky('child0000001', [30, 40, 60, 60, 0, 'frame0000001']));
    const index = new BoardIndex(doc);
    expect(box(index.entry('plain0000001'))).toEqual([10, 20, 110, 70]);
    const turned = index.entry('turned000001');
    expect(turned?.minX).toBeCloseTo(25, 9);
    expect(turned?.maxX).toBeCloseTo(75, 9);
    expect(turned?.minY).toBeCloseTo(175, 9);
    expect(turned?.maxY).toBeCloseTo(275, 9);
    expect(box(index.entry('child0000001'))).toEqual([530, 540, 590, 600]);
    expect(index.size).toBe(4);
    expect(index.bounds()).toEqual({ x: 10, y: 20, w: 890, h: 780 });
    expect(index.childrenOf('frame0000001')).toEqual(['child0000001']);
    index.dispose();
  });

  it('indexes a connector by its straight route between resolved endpoints', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('left00000001', [0, 0, 100, 100, 0, null]));
    addItem(doc, sticky('right0000001', [400, 0, 100, 100, 0, null]));
    addItem(
      doc,
      connector(
        'link00000001',
        { i: 'left00000001', s: 'r', o: 0.5 },
        { i: 'right0000001', s: 'l', o: 0.5 },
      ),
    );
    addItem(doc, connector('free00000001', { x: 700, y: 700 }, { x: 600, y: 900 }));
    addItem(doc, connector('lost00000001', { i: 'ghost0000000', s: 'r', o: 0.5 }, { x: 1, y: 1 }));
    const index = new BoardIndex(doc);
    const link = index.entry('link00000001');
    expect(link?.kind).toBe('connector');
    expect(box(link)).toEqual([100, 50, 400, 50]);
    expect(box(index.entry('free00000001'))).toEqual([600, 700, 700, 900]);
    // An endpoint on a missing item without a pt hint leaves the connector unindexed.
    expect(index.entry('lost00000001')).toBeUndefined();
    expect(index.dependentsOf('left00000001')).toEqual(['link00000001']);
    expect(index.dependentsOf('ghost0000000')).toEqual(['lost00000001']);
    index.dispose();
  });

  it('includes waypoints in the route bounds and uses the pt hint for a missing item', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('left00000001', [0, 0, 100, 100, 0, null]));
    addItem(
      doc,
      makeItem({
        id: 'bend00000001',
        t: 'connector',
        g: [0, 0, 0, 0, 0, null],
        z: 'a9',
        c: {
          a: { i: 'left00000001', s: 'r', o: 0.5 },
          b: { i: 'ghost0000000', s: 'l', o: 0.5, pt: [300, 300] },
          wp: [[200, -80]],
        },
      }),
    );
    const index = new BoardIndex(doc);
    expect(box(index.entry('bend00000001'))).toEqual([100, -80, 300, 300]);
    index.dispose();
  });
});

describe('BoardIndex follows the document', () => {
  it('follows add, move, resize, rotate and delete', () => {
    const doc = createBoardDoc();
    const index = new BoardIndex(doc);
    expect(index.size).toBe(0);
    addItem(doc, sticky('item00000001', [0, 0, 100, 100, 0, null]));
    expect(ids(index, { x: 10, y: 10, w: 5, h: 5 })).toEqual(['item00000001']);
    setGeometry(doc, 'item00000001', [1000, 1000, 100, 100, 0, null]);
    expect(ids(index, { x: 10, y: 10, w: 5, h: 5 })).toEqual([]);
    expect(ids(index, { x: 1010, y: 1010, w: 5, h: 5 })).toEqual(['item00000001']);
    setGeometry(doc, 'item00000001', [1000, 1000, 400, 100, 0, null]);
    expect(box(index.entry('item00000001'))).toEqual([1000, 1000, 1400, 1100]);
    setGeometry(doc, 'item00000001', [1000, 1000, 400, 100, 90, null]);
    expect(index.entry('item00000001')?.minY).toBeCloseTo(850, 9);
    deleteItems(doc, ['item00000001'], { frameChildren: 'keep' });
    expect(index.size).toBe(0);
    expect(index.entry('item00000001')).toBeUndefined();
    expectSameAsFresh(doc, index);
    index.dispose();
  });

  it('ignores text and style edits but keeps ranks fresh for hit testing', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('item00000001', [0, 0, 100, 100, 0, null], 'a0'));
    addItem(doc, sticky('item00000002', [0, 0, 100, 100, 0, null], 'a1'));
    const index = new BoardIndex(doc);
    const before = index.entry('item00000001');
    const tx = getItems(doc).get('item00000001')?.get('tx');
    if (!(tx instanceof Y.XmlFragment)) throw new Error('no text');
    setPlainText(tx, 'hello');
    setStyle(doc, 'item00000001', { color: 'pink' });
    expect(index.entry('item00000001')).toBe(before);
    expect(index.get('item00000001')?.s['color']).toBe('pink');
    expect(index.hitTest({ x: 50, y: 50 })).toBe('item00000002');
    getItems(doc).get('item00000001')?.set('z', 'a5');
    expect(index.hitTest({ x: 50, y: 50 })).toBe('item00000001');
    index.dispose();
  });

  it('follows a frame move: children and their connectors move with it', () => {
    const doc = createBoardDoc();
    addItem(
      doc,
      makeItem({ id: 'frame0000001', t: 'frame', g: [0, 0, 600, 400, 0, null], z: 'a0' }),
    );
    addItem(doc, sticky('child0000001', [50, 50, 100, 100, 0, 'frame0000001'], 'a1'));
    addItem(doc, sticky('outer0000001', [1000, 50, 100, 100, 0, null], 'a2'));
    addItem(
      doc,
      connector(
        'link00000001',
        { i: 'child0000001', s: 'r', o: 0.5 },
        { i: 'outer0000001', s: 'l', o: 0.5 },
      ),
    );
    const index = new BoardIndex(doc);
    expect(box(index.entry('link00000001'))).toEqual([150, 100, 1000, 100]);
    const oldRoute = { x: 160, y: 95, w: 10, h: 10 };
    expect(ids(index, oldRoute)).toContain('link00000001');

    setGeometry(doc, 'frame0000001', [0, 500, 600, 400, 0, null]);
    expect(box(index.entry('child0000001'))).toEqual([50, 550, 150, 650]);
    expect(box(index.entry('frame0000001'))).toEqual([0, 500, 600, 900]);
    expect(box(index.entry('link00000001'))).toEqual([150, 100, 1000, 600]);
    // The old route area at y 95..105 now only holds the connector's top edge (outer item end).
    expect(ids(index, { x: 160, y: 300, w: 10, h: 10 })).toEqual(['link00000001']);
    expect(ids(index, { x: 60, y: 60, w: 10, h: 10 })).toEqual([]);
    expectSameAsFresh(doc, index);

    // Moving the frame together with its child in one transaction works the same.
    doc.transact(() => {
      setGeometry(doc, 'frame0000001', [100, 100, 600, 400, 0, null]);
      setGeometry(doc, 'child0000001', [10, 10, 100, 100, 0, 'frame0000001']);
    });
    expect(box(index.entry('child0000001'))).toEqual([110, 110, 210, 210]);
    expectSameAsFresh(doc, index);
    index.dispose();
  });

  it('re-indexes a connector when an attached item moves (old and new route bounds)', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('left00000001', [0, 0, 100, 100, 0, null]));
    addItem(doc, sticky('right0000001', [400, 0, 100, 100, 0, null]));
    addItem(
      doc,
      connector(
        'link00000001',
        { i: 'left00000001', s: 'r', o: 0.5 },
        { i: 'right0000001', s: 'l', o: 0.5 },
      ),
    );
    const index = new BoardIndex(doc);
    expect(box(index.entry('link00000001'))).toEqual([100, 50, 400, 50]);
    const probeNew = { x: 395, y: 340, w: 10, h: 10 };
    expect(ids(index, probeNew)).toEqual([]);

    setGeometry(doc, 'right0000001', [400, 300, 100, 100, 0, null]);
    expect(box(index.entry('link00000001'))).toEqual([100, 50, 400, 350]);
    expect(ids(index, probeNew)).toEqual(['link00000001', 'right0000001']);

    // Move the left item far away: the old route area is no longer covered.
    setGeometry(doc, 'left00000001', [2000, 2000, 100, 100, 0, null]);
    setGeometry(doc, 'right0000001', [3000, 2000, 100, 100, 0, null]);
    expect(ids(index, { x: 100, y: 50, w: 300, h: 1 })).toEqual([]);
    expect(box(index.entry('link00000001'))).toEqual([2100, 2050, 3000, 2050]);
    expectSameAsFresh(doc, index);
    index.dispose();
  });

  it('drops a deleted connector and re-routes connectors of a deleted item as free ends', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('left00000001', [0, 0, 100, 100, 0, null]));
    addItem(doc, sticky('right0000001', [400, 0, 100, 100, 0, null]));
    addItem(
      doc,
      connector(
        'link00000001',
        { i: 'left00000001', s: 'r', o: 0.5 },
        { i: 'right0000001', s: 'l', o: 0.5 },
      ),
    );
    addItem(
      doc,
      connector('other0000001', { i: 'left00000001', s: 't', o: 0.5 }, { x: -200, y: -200 }),
    );
    const index = new BoardIndex(doc);
    expect(index.dependentsOf('left00000001')).toEqual(['link00000001', 'other0000001']);

    deleteItems(doc, ['right0000001'], { frameChildren: 'keep' });
    expect(index.entry('right0000001')).toBeUndefined();
    // The connector keeps the captured free point where the item's left side was.
    expect(box(index.entry('link00000001'))).toEqual([100, 50, 400, 50]);
    expectSameAsFresh(doc, index);

    deleteItems(doc, ['link00000001'], { frameChildren: 'keep' });
    expect(index.entry('link00000001')).toBeUndefined();
    expect(index.dependentsOf('left00000001')).toEqual(['other0000001']);
    expect(index.size).toBe(2);
    expectSameAsFresh(doc, index);

    deleteItems(doc, ['left00000001'], { frameChildren: 'keep' });
    expect(index.dependentsOf('left00000001')).toEqual(['other0000001']);
    expect(box(index.entry('other0000001'))).toEqual([-200, -200, 50, 0]);
    expectSameAsFresh(doc, index);
    index.dispose();
  });

  it('follows an endpoint retarget', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('left00000001', [0, 0, 100, 100, 0, null]));
    addItem(doc, sticky('right0000001', [400, 0, 100, 100, 0, null]));
    addItem(doc, sticky('third0000001', [0, 600, 100, 100, 0, null]));
    addItem(
      doc,
      connector(
        'link00000001',
        { i: 'left00000001', s: 'r', o: 0.5 },
        { i: 'right0000001', s: 'l', o: 0.5 },
      ),
    );
    const index = new BoardIndex(doc);
    expect(index.dependentsOf('right0000001')).toEqual(['link00000001']);

    const cMap = getItems(doc).get('link00000001')?.get('c');
    if (!(cMap instanceof Y.Map)) throw new Error('no connector data');
    cMap.set('b', { i: 'third0000001', s: 't', o: 0.5 });
    expect(index.dependentsOf('right0000001')).toEqual([]);
    expect(index.dependentsOf('third0000001')).toEqual(['link00000001']);
    expect(box(index.entry('link00000001'))).toEqual([50, 50, 100, 600]);
    expectSameAsFresh(doc, index);

    // Moving the old target no longer touches the connector; moving the new one does.
    setGeometry(doc, 'right0000001', [900, 900, 100, 100, 0, null]);
    expect(box(index.entry('link00000001'))).toEqual([50, 50, 100, 600]);
    setGeometry(doc, 'third0000001', [0, 800, 100, 100, 0, null]);
    expect(box(index.entry('link00000001'))).toEqual([50, 50, 100, 800]);
    expectSameAsFresh(doc, index);
    index.dispose();
  });

  it('follows reparenting in and out of a frame', () => {
    const doc = createBoardDoc();
    addItem(
      doc,
      makeItem({ id: 'frame0000001', t: 'frame', g: [200, 200, 500, 500, 0, null], z: 'a0' }),
    );
    addItem(doc, sticky('item00000001', [250, 250, 50, 50, 0, null], 'a1'));
    const index = new BoardIndex(doc);
    expect(index.childrenOf('frame0000001')).toEqual([]);
    reparent(doc, 'item00000001', 'frame0000001');
    expect(index.childrenOf('frame0000001')).toEqual(['item00000001']);
    expect(box(index.entry('item00000001'))).toEqual([250, 250, 300, 300]);
    setGeometry(doc, 'frame0000001', [0, 0, 500, 500, 0, null]);
    expect(box(index.entry('item00000001'))).toEqual([50, 50, 100, 100]);
    reparent(doc, 'item00000001', null);
    expect(index.childrenOf('frame0000001')).toEqual([]);
    setGeometry(doc, 'frame0000001', [900, 900, 500, 500, 0, null]);
    expect(box(index.entry('item00000001'))).toEqual([50, 50, 100, 100]);
    expectSameAsFresh(doc, index);
    index.dispose();
  });

  it('keeps children indexed when their frame is deleted', () => {
    const doc = createBoardDoc();
    addItem(
      doc,
      makeItem({ id: 'frame0000001', t: 'frame', g: [100, 100, 500, 500, 0, null], z: 'a0' }),
    );
    addItem(doc, sticky('child0000001', [10, 10, 50, 50, 0, 'frame0000001'], 'a1'));
    const index = new BoardIndex(doc);
    expect(box(index.entry('child0000001'))).toEqual([110, 110, 160, 160]);
    deleteItems(doc, ['frame0000001'], { frameChildren: 'delete' });
    expect(index.size).toBe(0);
    expectSameAsFresh(doc, index);
    index.dispose();
  });

  it('re-routes dependents through the injected routeBounds', () => {
    const doc = createBoardDoc();
    addItem(doc, sticky('left00000001', [0, 0, 100, 100, 0, null]));
    addItem(doc, sticky('right0000001', [400, 0, 100, 100, 0, null]));
    addItem(
      doc,
      connector(
        'link00000001',
        { i: 'left00000001', s: 'r', o: 0.5 },
        { i: 'right0000001', s: 'l', o: 0.5 },
      ),
    );
    const calls: string[] = [];
    const routeBounds: RouteBounds = (item, items) => {
      calls.push(item.id);
      const left = items.get('left00000001');
      return { x: left?.g[0] ?? 0, y: -50, w: 500, h: 10 };
    };
    const index = new BoardIndex(doc, { routeBounds });
    expect(calls).toEqual(['link00000001']);
    expect(box(index.entry('link00000001'))).toEqual([0, -50, 500, -40]);
    setGeometry(doc, 'left00000001', [20, 0, 100, 100, 0, null]);
    expect(calls).toEqual(['link00000001', 'link00000001']);
    expect(box(index.entry('link00000001'))).toEqual([20, -50, 520, -40]);
    // A null route leaves the connector unindexed.
    const none = new BoardIndex(doc, { routeBounds: () => null });
    expect(none.entry('link00000001')).toBeUndefined();
    none.dispose();
    index.dispose();
  });

  it('stops following after dispose', () => {
    const doc = createBoardDoc();
    const index = new BoardIndex(doc);
    addItem(doc, sticky('item00000001', [0, 0, 10, 10, 0, null]));
    expect(index.size).toBe(1);
    index.dispose();
    expect(index.size).toBe(0);
    addItem(doc, sticky('item00000002', [0, 0, 10, 10, 0, null]));
    expect(index.size).toBe(0);
  });

  it('follows changes that arrive from another replica', () => {
    const a = createBoardDoc();
    const b = new Y.Doc();
    Y.applyUpdate(b, Y.encodeStateAsUpdate(a));
    const index = new BoardIndex(b);
    addItem(a, sticky('item00000001', [0, 0, 100, 100, 0, null]));
    addItem(
      a,
      makeItem({ id: 'frame0000001', t: 'frame', g: [500, 0, 300, 300, 0, null], z: 'a0' }),
    );
    addItem(a, sticky('child0000001', [10, 10, 20, 20, 0, 'frame0000001'], 'a2'));
    Y.applyUpdate(b, Y.encodeStateAsUpdate(a, Y.encodeStateVector(b)));
    expect(index.size).toBe(3);
    setGeometry(a, 'frame0000001', [600, 100, 300, 300, 0, null]);
    deleteItems(a, ['item00000001'], { frameChildren: 'keep' });
    Y.applyUpdate(b, Y.encodeStateAsUpdate(a, Y.encodeStateVector(b)));
    expect(box(index.entry('child0000001'))).toEqual([610, 110, 630, 130]);
    expect(index.entry('item00000001')).toBeUndefined();
    expectSameAsFresh(b, index);
    index.dispose();
  });
});

describe('BoardIndex queries', () => {
  function board(): { doc: Y.Doc; index: BoardIndex } {
    const doc = createBoardDoc();
    addItem(
      doc,
      makeItem({ id: 'frame0000001', t: 'frame', g: [0, 0, 600, 400, 0, null], z: 'a0' }),
    );
    addItem(doc, sticky('under0000001', [50, 50, 100, 100, 0, 'frame0000001'], 'a1'));
    addItem(doc, sticky('over00000001', [100, 100, 100, 100, 0, 'frame0000001'], 'a2'));
    addItem(doc, sticky('tiedA0000001', [700, 0, 100, 100, 0, null], 'a3'));
    addItem(doc, sticky('tiedB0000001', [700, 0, 100, 100, 0, null], 'a3'));
    addItem(doc, sticky('turned000001', [900, 0, 200, 20, 45, null], 'a4'));
    return { doc, index: new BoardIndex(doc) };
  }

  it('hit tests: the highest (z, id) candidate wins', () => {
    const { index } = board();
    expect(index.hitTest({ x: 120, y: 120 })).toBe('over00000001');
    expect(index.hitTest({ x: 60, y: 60 })).toBe('under0000001');
    expect(index.hitTest({ x: 500, y: 350 })).toBe('frame0000001');
    expect(index.hitTest({ x: 750, y: 50 })).toBe('tiedB0000001');
    expect(index.hitTest({ x: 2000, y: 2000 })).toBeUndefined();
    expect(index.hitTestAll({ x: 120, y: 120 })).toEqual([
      'over00000001',
      'under0000001',
      'frame0000001',
    ]);
    index.dispose();
  });

  it('hit tests rotated items by their shape, honours tolerance and filter', () => {
    const { index } = board();
    // The bar is a thin diagonal: the corner of its bounding box is not a hit.
    const bar = index.entry('turned000001');
    if (!bar) throw new Error('no entry');
    expect(index.hitTest({ x: bar.minX + 2, y: bar.minY + 2 })).toBeUndefined();
    expect(index.hitTest({ x: 1000, y: 10 })).toBe('turned000001');
    expect(index.hitTest({ x: 1000, y: 45 })).toBeUndefined();
    expect(index.hitTest({ x: 1000, y: 45 }, { tolerance: 40 })).toBe('turned000001');
    expect(index.hitTest({ x: 120, y: 120 }, { filter: (item) => item.t === 'frame' })).toBe(
      'frame0000001',
    );
    index.dispose();
  });

  it('hit tests connectors through an injected exact test, bounds by default', () => {
    const doc = createBoardDoc();
    addItem(doc, connector('link00000001', { x: 0, y: 0 }, { x: 100, y: 100 }, 'a5'));
    addItem(doc, sticky('under0000001', [0, 0, 100, 100, 0, null], 'a1'));
    const plain = new BoardIndex(doc);
    expect(plain.hitTest({ x: 90, y: 10 })).toBe('link00000001');
    plain.dispose();
    const exact = new BoardIndex(doc, {
      connectorHit: (_item, point, tolerance) => Math.abs(point.x - point.y) <= tolerance,
    });
    expect(exact.hitTest({ x: 90, y: 10 })).toBe('under0000001');
    expect(exact.hitTest({ x: 50, y: 50 })).toBe('link00000001');
    exact.dispose();
  });

  it('finds ids in a rectangle: intersect uses the shape, contain uses the box', () => {
    const { index } = board();
    expect(index.idsInRect({ x: 40, y: 40, w: 120, h: 120 })).toEqual([
      'frame0000001',
      'under0000001',
      'over00000001',
    ]);
    expect(index.idsInRect({ x: 40, y: 40, w: 120, h: 120 }, { mode: 'contain' })).toEqual([
      'under0000001',
    ]);
    expect(index.idsInRect({ x: 650, y: -50, w: 200, h: 200 }, { mode: 'contain' })).toEqual([
      'tiedA0000001',
      'tiedB0000001',
    ]);
    const bar = index.entry('turned000001');
    if (!bar) throw new Error('no entry');
    // A marquee in the corner of the bar's box does not touch the bar itself.
    const corner = { x: bar.minX, y: bar.minY, w: 5, h: 5 };
    expect(index.search(corner).map((entry) => entry.id)).toContain('turned000001');
    expect(index.idsInRect(corner)).toEqual([]);
    index.dispose();
  });
});

describe('BoardIndex under random edits (seeded)', () => {
  it('equals an index built from scratch after every operation', () => {
    const rng = createRng(20261031);
    const doc = createBoardDoc();
    const index = new BoardIndex(doc);
    const pick = <T>(list: readonly T[]): T | undefined => list[Math.floor(rng() * list.length)];
    const idsOf = (filter: (t: string) => boolean): string[] => {
      const found: string[] = [];
      getItems(doc).forEach((map, id) => {
        const t = map.get('t');
        if (typeof t === 'string' && filter(t)) found.push(id);
      });
      return found.sort();
    };
    let counter = 0;
    const newId = (): string => {
      counter += 1;
      return `r${counter.toString().padStart(11, '0')}`;
    };
    for (let step = 0; step < 400; step += 1) {
      const roll = rng();
      const frames = idsOf((t) => t === 'frame');
      const nodes = idsOf((t) => t !== 'connector' && t !== 'frame');
      const everything = idsOf((t) => t !== 'connector');
      const connectors = idsOf((t) => t === 'connector');
      if (roll < 0.15) {
        addItem(
          doc,
          makeItem({
            id: newId(),
            t: 'frame',
            g: [rng() * 1000, rng() * 1000, 200 + rng() * 300, 200 + rng() * 300, 0, null],
            z: 'a0',
          }),
        );
      } else if (roll < 0.35) {
        const frame = rng() < 0.4 ? pick(frames) : undefined;
        addItem(
          doc,
          makeItem({
            id: newId(),
            g: [
              rng() * 600,
              rng() * 600,
              20 + rng() * 100,
              20 + rng() * 100,
              rng() < 0.3 ? rng() * 90 : 0,
              frame ?? null,
            ],
            z: 'a1',
          }),
        );
      } else if (roll < 0.5) {
        const a = pick(everything);
        const b = pick(everything);
        const end = (id: string | undefined): Record<string, unknown> =>
          id && rng() < 0.7
            ? { i: id, s: pick(['auto', 't', 'r', 'b', 'l']) ?? 'auto', o: rng() }
            : { x: rng() * 1000, y: rng() * 1000 };
        addItem(doc, connector(newId(), end(a), end(b), 'a9'));
      } else if (roll < 0.7) {
        const id = pick([...nodes, ...frames]);
        const map = id ? getItems(doc).get(id) : undefined;
        const g = map?.get('g');
        if (id && Array.isArray(g)) {
          const next = [...(g as Geometry)] as Geometry;
          next[0] += rng() * 200 - 100;
          next[1] += rng() * 200 - 100;
          if (rng() < 0.3) next[2] = 10 + rng() * 150;
          setGeometry(doc, id, next);
        }
      } else if (roll < 0.8) {
        const id = pick(nodes);
        const frame = pick(frames);
        if (id) reparent(doc, id, rng() < 0.3 ? null : (frame ?? null));
      } else if (roll < 0.9) {
        const id = pick(connectors);
        const target = pick(everything);
        const cMap = id ? getItems(doc).get(id)?.get('c') : undefined;
        if (cMap instanceof Y.Map && target) {
          cMap.set(rng() < 0.5 ? 'a' : 'b', { i: target, s: 'auto', o: 0.5 });
        }
      } else {
        const id = pick([...everything, ...connectors]);
        if (id) deleteItems(doc, [id], { frameChildren: rng() < 0.5 ? 'keep' : 'delete' });
      }
      expectSameAsFresh(doc, index);
    }
    index.dispose();
  });
});

describe('BoardIndex after a parent becomes unreadable', () => {
  it('re-indexes the children and their connectors when a frame gets an unknown type and back', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'frame0000001', t: 'frame', g: [500, 500, 400, 300, 0, null] }));
    addItem(doc, sticky('child0000001', [30, 40, 60, 60, 0, 'frame0000001']));
    addItem(doc, sticky('other0000001', [0, 0, 50, 50, 0, null]));
    addItem(
      doc,
      connector(
        'link00000001',
        { i: 'child0000001', s: 'r', o: 0.5 },
        { i: 'other0000001', s: 'l', o: 0.5 },
      ),
    );
    const index = new BoardIndex(doc);
    expect(box(index.entry('child0000001'))).toEqual([530, 540, 590, 600]);
    const itemsMap = getItems(doc);

    doc.transact(() => {
      itemsMap.get('frame0000001')?.set('t', 'bogus');
    });
    expect(index.entry('frame0000001')).toBeUndefined();
    expect(box(index.entry('child0000001'))).toEqual([30, 40, 90, 100]);
    const fresh = new BoardIndex(doc);
    for (const id of ['child0000001', 'other0000001', 'link00000001', 'frame0000001']) {
      expect(index.entry(id)).toEqual(fresh.entry(id));
    }
    fresh.dispose();

    doc.transact(() => {
      itemsMap.get('frame0000001')?.set('t', 'frame');
    });
    expect(box(index.entry('child0000001'))).toEqual([530, 540, 590, 600]);
    expectSameAsFresh(doc, index);
    index.dispose();
  });
});

describe('BoardIndex rotated frames', () => {
  it('follows a frame being rotated, unrotated and deleted', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'frame0000001', t: 'frame', g: [0, 0, 400, 300, 0, null] }));
    addItem(doc, makeItem({ id: 'frame0000002', t: 'frame', g: [0, 0, 400, 300, 30, null] }));
    addItem(doc, sticky('plain0000001', [0, 0, 50, 50, 45, null]));
    const index = new BoardIndex(doc);
    expect(index.rotatedFrameIds()).toEqual(['frame0000002']);

    setGeometry(doc, 'frame0000001', [0, 0, 400, 300, 90, null]);
    expect(index.rotatedFrameIds()).toEqual(['frame0000001', 'frame0000002']);
    setGeometry(doc, 'frame0000001', [0, 0, 400, 300, 360, null]);
    expect(index.rotatedFrameIds()).toEqual(['frame0000002']);
    setGeometry(doc, 'frame0000002', [0, 0, 400, 300, 0, null]);
    expect(index.rotatedFrameIds()).toEqual([]);
    setGeometry(doc, 'frame0000002', [0, 0, 400, 300, 15, null]);
    expect(index.rotatedFrameIds()).toEqual(['frame0000002']);
    deleteItems(doc, ['frame0000002'], { frameChildren: 'keep' });
    expect(index.rotatedFrameIds()).toEqual([]);
    index.dispose();
  });
});
