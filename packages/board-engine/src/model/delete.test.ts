import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { makeItem } from '../testing/index.ts';
import { LOCAL_ORIGIN, createBoardDoc, getItems } from './doc.ts';
import { anchorPoint, deleteItems, restoreWasEndpoints } from './delete.ts';
import { addItem, indexById, readAllItems, readItem } from './items.ts';
import { resolveConnectorItem } from '../router/connector.ts';

const id = (name: string): string => name.padEnd(12, '_');
const SETUP = 'setup';

// A frame holding A, a root item B and a connector from A (right side) to B (left side).
function board(): Y.Doc {
  const doc = createBoardDoc();
  addItem(
    doc,
    makeItem({ id: id('F'), t: 'frame', g: [100, 100, 400, 300, 0, null], z: 'a0' }),
    SETUP,
  );
  addItem(
    doc,
    makeItem({
      id: id('A'),
      g: [10, 10, 50, 50, 0, id('F')],
      z: 'a1',
      text: 'hello',
      s: { fill: 'yellow' },
    }),
    SETUP,
  );
  addItem(doc, makeItem({ id: id('B'), g: [600, 100, 100, 100, 0, null], z: 'a2' }), SETUP);
  addItem(
    doc,
    makeItem({
      id: id('C'),
      t: 'connector',
      g: [160, 135, 440, 15, 0, null],
      z: 'a3',
      c: {
        a: { i: id('A'), s: 'r', o: 0.5, pt: [0, 0] },
        b: { i: id('B'), s: 'l', o: 0.5, pt: [600, 150] },
        shape: 'straight',
      },
    }),
    SETUP,
  );
  return doc;
}

function endpoint(doc: Y.Doc, connector: string, key: 'a' | 'b'): unknown {
  return readItem(doc, id(connector))?.c?.[key];
}

function countTransactions(doc: Y.Doc, run: () => void): number {
  let count = 0;
  const listener = (): void => {
    count += 1;
  };
  doc.on('afterTransaction', listener);
  run();
  doc.off('afterTransaction', listener);
  return count;
}

describe('anchorPoint', () => {
  const rect = { x: 0, y: 0, w: 100, h: 50, r: 0 };

  it('finds the point on each side at an offset', () => {
    expect(anchorPoint(rect, 't', 0.25)).toEqual({ x: 25, y: 0 });
    expect(anchorPoint(rect, 'b', 1)).toEqual({ x: 100, y: 50 });
    expect(anchorPoint(rect, 'l', 0.5)).toEqual({ x: 0, y: 25 });
    expect(anchorPoint(rect, 'r', 0)).toEqual({ x: 100, y: 0 });
  });

  it('uses the middle of the facing side for auto, or the centre when unknown', () => {
    expect(anchorPoint(rect, 'auto', 0.5)).toEqual({ x: 50, y: 25 });
    expect(anchorPoint(rect, 'auto', 0.5, { x: 500, y: 25 })).toEqual({ x: 100, y: 25 });
    expect(anchorPoint(rect, 'auto', 0.5, { x: -500, y: 25 })).toEqual({ x: 0, y: 25 });
    expect(anchorPoint(rect, 'auto', 0.5, { x: 50, y: -400 })).toEqual({ x: 50, y: 0 });
    expect(anchorPoint(rect, 'auto', 0.5, { x: 50, y: 400 })).toEqual({ x: 50, y: 50 });
  });

  it('applies the rotation around the centre', () => {
    const point = anchorPoint({ ...rect, r: 90 }, 'r', 0.5);
    expect(point.x).toBeCloseTo(50);
    expect(point.y).toBeCloseTo(75);
  });
});

describe('deleteItems', () => {
  it('captures the connector point with was, in one transaction', () => {
    const doc = board();
    let removed: string[] = [];
    const transactions = countTransactions(doc, () => {
      removed = deleteItems(doc, [id('A')], { frameChildren: 'keep' });
    });
    expect(transactions).toBe(1);
    expect(removed).toEqual([id('A')]);
    expect(readItem(doc, id('A'))).toBeUndefined();
    // A sits at world (110, 110) with size 50: the right side middle is (160, 135).
    expect(endpoint(doc, 'C', 'a')).toEqual({
      x: 160,
      y: 135,
      was: { i: id('A'), s: 'r', o: 0.5 },
    });
    expect(endpoint(doc, 'C', 'b')).toEqual({ i: id('B'), s: 'l', o: 0.5, pt: [600, 150] });
  });

  it('resolves auto sides toward the other end', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('B'), g: [600, 100, 100, 100, 0, null] }));
    addItem(
      doc,
      makeItem({
        id: id('C'),
        t: 'connector',
        c: { a: { i: id('B'), s: 'auto', o: 0.5 }, b: { x: 0, y: 150 } },
      }),
    );
    deleteItems(doc, [id('B')], { frameChildren: 'keep' });
    expect(endpoint(doc, 'C', 'a')).toEqual({
      x: 600,
      y: 150,
      was: { i: id('B'), s: 'auto', o: 0.5 },
    });
    expect(endpoint(doc, 'C', 'b')).toEqual({ x: 0, y: 150 });
  });

  it('captures both ends when both items are deleted, and skips deleted connectors', () => {
    const doc = board();
    addItem(
      doc,
      makeItem({
        id: id('D'),
        t: 'connector',
        c: { a: { i: id('A'), s: 'b', o: 0, pt: [0, 0] }, b: { x: 1, y: 1 } },
      }),
    );
    const removed = deleteItems(doc, [id('A'), id('B'), id('D')], { frameChildren: 'keep' });
    expect(removed.sort()).toEqual([id('A'), id('B'), id('D')].sort());
    expect(endpoint(doc, 'C', 'a')).toMatchObject({ x: 160, y: 135 });
    expect(endpoint(doc, 'C', 'b')).toMatchObject({ x: 600, y: 150, was: { i: id('B') } });
    expect(readItem(doc, id('D'))).toBeUndefined();
  });

  it('ignores unknown ids and writes nothing for them', () => {
    const doc = board();
    const transactions = countTransactions(doc, () => {
      expect(deleteItems(doc, [id('nope')], { frameChildren: 'keep' })).toEqual([]);
    });
    expect(transactions).toBe(0);
  });

  it('undo restores the item and the attachment together', () => {
    const doc = board();
    const undo = new Y.UndoManager(getItems(doc), {
      trackedOrigins: new Set([LOCAL_ORIGIN]),
      captureTimeout: 0,
    });
    const before = readItem(doc, id('A'));
    deleteItems(doc, [id('A')], { frameChildren: 'keep' });
    expect(readItem(doc, id('A'))).toBeUndefined();
    undo.undo();
    expect(readItem(doc, id('A'))).toEqual(before);
    expect(readItem(doc, id('A'))?.text).toBe('hello');
    expect(endpoint(doc, 'C', 'a')).toEqual({ i: id('A'), s: 'r', o: 0.5, pt: [0, 0] });
    undo.redo();
    expect(readItem(doc, id('A'))).toBeUndefined();
    expect(endpoint(doc, 'C', 'a')).toMatchObject({ x: 160, y: 135, was: { i: id('A') } });
  });

  describe('frames', () => {
    it('keep: children get world coordinates and stay, in one transaction', () => {
      const doc = board();
      const transactions = countTransactions(doc, () => {
        deleteItems(doc, [id('F')], { frameChildren: 'keep' });
      });
      expect(transactions).toBe(1);
      expect(readItem(doc, id('F'))).toBeUndefined();
      expect(readItem(doc, id('A'))?.g).toEqual([110, 110, 50, 50, 0, null]);
      // A still exists, so its connector keeps the attachment.
      expect(endpoint(doc, 'C', 'a')).toEqual({ i: id('A'), s: 'r', o: 0.5, pt: [0, 0] });
    });

    it('delete: children go too and their connectors are captured', () => {
      const doc = board();
      const transactions = countTransactions(doc, () => {
        const removed = deleteItems(doc, [id('F')], { frameChildren: 'delete' });
        expect(removed.sort()).toEqual([id('A'), id('F')].sort());
      });
      expect(transactions).toBe(1);
      expect(readItem(doc, id('A'))).toBeUndefined();
      expect(endpoint(doc, 'C', 'a')).toEqual({
        x: 160,
        y: 135,
        was: { i: id('A'), s: 'r', o: 0.5 },
      });
    });

    it('keep: a child that is also selected is deleted, not rewritten', () => {
      const doc = board();
      deleteItems(doc, [id('F'), id('A')], { frameChildren: 'keep' });
      expect(readItem(doc, id('A'))).toBeUndefined();
      expect(endpoint(doc, 'C', 'a')).toMatchObject({ x: 160, y: 135 });
    });

    it('undo of a frame delete with children restores everything', () => {
      const doc = board();
      const undo = new Y.UndoManager(getItems(doc), {
        trackedOrigins: new Set([LOCAL_ORIGIN]),
        captureTimeout: 0,
      });
      const frame = readItem(doc, id('F'));
      const child = readItem(doc, id('A'));
      deleteItems(doc, [id('F')], { frameChildren: 'delete' });
      undo.undo();
      expect(readItem(doc, id('F'))).toEqual(frame);
      expect(readItem(doc, id('A'))).toEqual(child);
      expect(endpoint(doc, 'C', 'a')).toEqual({ i: id('A'), s: 'r', o: 0.5, pt: [0, 0] });
    });

    it('undo of a keep delete puts the child back inside the frame', () => {
      const doc = board();
      const undo = new Y.UndoManager(getItems(doc), {
        trackedOrigins: new Set([LOCAL_ORIGIN]),
        captureTimeout: 0,
      });
      deleteItems(doc, [id('F')], { frameChildren: 'keep' });
      undo.undo();
      expect(readItem(doc, id('F'))?.g).toEqual([100, 100, 400, 300, 0, null]);
      expect(readItem(doc, id('A'))?.g).toEqual([10, 10, 50, 50, 0, id('F')]);
    });
  });
});

describe('restoreWasEndpoints', () => {
  it('re-attaches ends whose item exists again, with the captured point as pt', () => {
    const doc = board();
    const original = readItem(doc, id('B'));
    deleteItems(doc, [id('B')], { frameChildren: 'keep' });
    expect(restoreWasEndpoints(doc)).toBe(false);
    if (!original) throw new Error('no B');
    addItem(doc, makeItem({ id: id('B'), g: [...original.g], z: original.z }));
    expect(restoreWasEndpoints(doc)).toBe(true);
    expect(endpoint(doc, 'C', 'b')).toEqual({ i: id('B'), s: 'l', o: 0.5, pt: [600, 150] });
    expect(restoreWasEndpoints(doc)).toBe(false);
  });
});

describe('deleteItems captures the rendered endpoint', () => {
  function autoBoard(a: [number, number, number, number, number], other: [number, number]): Y.Doc {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('A'), g: [a[0], a[1], a[2], a[3], a[4], null] }), SETUP);
    addItem(doc, makeItem({ id: id('B'), g: [other[0], other[1], 100, 60, 0, null] }), SETUP);
    addItem(
      doc,
      makeItem({
        id: id('C'),
        t: 'connector',
        c: { a: { i: id('A'), s: 'auto', o: 0.5 }, b: { i: id('B'), s: 'auto', o: 0.5 } },
      }),
      SETUP,
    );
    return doc;
  }

  function startPoint(doc: Y.Doc): { x: number; y: number } {
    const byId = indexById(readAllItems(doc));
    const connector = byId.get(id('C'));
    const resolved = connector ? resolveConnectorItem(connector, byId) : undefined;
    if (!resolved) throw new Error('unresolved');
    return resolved.start.point;
  }

  it.each([
    ['rotated square', [0, 0, 100, 100, 90], [300, 0]],
    ['wide rect', [0, 0, 200, 40, 0], [100, 300]],
    ['tall rotated rect', [0, 0, 40, 200, 30], [400, 50]],
  ] as const)('%s: the free end sits where the router drew it', (_name, a, other) => {
    const doc = autoBoard([...a], [...other]);
    const before = startPoint(doc);
    deleteItems(doc, [id('A')], { frameChildren: 'keep' });
    const end = endpoint(doc, 'C', 'a') as { x: number; y: number };
    expect(end.x).toBeCloseTo(before.x, 9);
    expect(end.y).toBeCloseTo(before.y, 9);
  });
});
