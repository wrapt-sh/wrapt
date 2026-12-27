import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { connectPeers, itemsJSON, makeItem } from '../testing/index.ts';
import { NORMALIZER_ORIGIN, createBoardDoc, getItems } from './doc.ts';
import { deleteItems } from './delete.ts';
import { normalizeBoard } from './normalize.ts';
import { addItem, readAllItems, readItem, setGeometry } from './items.ts';
import { isAttachedEndpoint, parseEndpoint } from './types.ts';

const id = (name: string): string => name.padEnd(12, '_');

function endpoint(doc: Y.Doc, connector: string, key: 'a' | 'b'): unknown {
  return readItem(doc, id(connector))?.c?.[key];
}

function recordTransactions(doc: Y.Doc): unknown[] {
  const origins: unknown[] = [];
  doc.on('afterTransaction', (transaction: Y.Transaction) => origins.push(transaction.origin));
  return origins;
}

describe('normalizeBoard', () => {
  it('turns an endpoint attached to a missing item into a free end at pt', () => {
    const doc = createBoardDoc();
    addItem(
      doc,
      makeItem({
        id: id('C'),
        t: 'connector',
        c: {
          a: { i: id('ghost'), s: 'r', o: 0.25, pt: [5, 6] },
          b: { i: id('ghost2'), s: 'auto', o: 0.5 },
        },
      }),
    );
    const origins = recordTransactions(doc);
    expect(normalizeBoard(doc)).toBe(true);
    expect(origins).toEqual([NORMALIZER_ORIGIN]);
    expect(endpoint(doc, 'C', 'a')).toEqual({
      x: 5,
      y: 6,
      was: { i: id('ghost'), s: 'r', o: 0.25 },
    });
    expect(endpoint(doc, 'C', 'b')).toEqual({
      x: 0,
      y: 0,
      was: { i: id('ghost2'), s: 'auto', o: 0.5 },
    });
  });

  it('makes a child of a missing frame a root item, keeping its numbers', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('child'), g: [10, 20, 30, 40, 15, id('gone')] }));
    addItem(doc, makeItem({ id: id('fine'), g: [1, 2, 3, 4, 0, null] }));
    expect(normalizeBoard(doc)).toBe(true);
    expect(readItem(doc, id('child'))?.g).toEqual([10, 20, 30, 40, 15, null]);
    expect(readItem(doc, id('fine'))?.g).toEqual([1, 2, 3, 4, 0, null]);
  });

  it('leaves a healthy board alone and is idempotent', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('F'), t: 'frame' }));
    addItem(doc, makeItem({ id: id('A'), g: [1, 1, 5, 5, 0, id('F')] }));
    addItem(
      doc,
      makeItem({
        id: id('C'),
        t: 'connector',
        c: { a: { i: id('A'), s: 'r', o: 0.5, pt: [0, 0] }, b: { x: 3, y: 4 } },
      }),
    );
    const origins = recordTransactions(doc);
    expect(normalizeBoard(doc)).toBe(false);
    expect(origins).toEqual([]);
    deleteItems(doc, [id('A')], { frameChildren: 'keep' });
    expect(normalizeBoard(doc)).toBe(false);
    addItem(doc, makeItem({ id: id('G'), g: [1, 1, 5, 5, 0, id('gone')] }));
    expect(normalizeBoard(doc)).toBe(true);
    const snapshot = JSON.stringify(itemsJSON(doc));
    expect(normalizeBoard(doc)).toBe(false);
    expect(JSON.stringify(itemsJSON(doc))).toBe(snapshot);
  });

  it('re-attaches a free end when its was item exists again, in one transaction with the rest', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: id('A'), g: [0, 0, 100, 100, 0, null] }));
    addItem(
      doc,
      makeItem({
        id: id('C'),
        t: 'connector',
        c: { a: { i: id('A'), s: 'b', o: 0.5, pt: [0, 0] }, b: { x: 9, y: 9 } },
      }),
    );
    deleteItems(doc, [id('A')], { frameChildren: 'keep' });
    addItem(doc, makeItem({ id: id('A'), g: [0, 0, 100, 100, 0, null] }));
    addItem(doc, makeItem({ id: id('orphan'), g: [4, 4, 4, 4, 0, id('gone')] }));
    const origins = recordTransactions(doc);
    expect(normalizeBoard(doc)).toBe(true);
    expect(origins).toEqual([NORMALIZER_ORIGIN]);
    expect(endpoint(doc, 'C', 'a')).toEqual({ i: id('A'), s: 'b', o: 0.5, pt: [50, 100] });
    expect(readItem(doc, id('orphan'))?.g[5]).toBeNull();
  });

  describe('replicas', () => {
    function base(): Y.Doc {
      const doc = createBoardDoc();
      addItem(
        doc,
        makeItem({ id: id('F'), t: 'frame', g: [100, 100, 400, 300, 0, null], z: 'a0' }),
      );
      addItem(doc, makeItem({ id: id('A'), g: [10, 10, 50, 50, 0, id('F')], z: 'a1', text: 'x' }));
      addItem(doc, makeItem({ id: id('B'), g: [600, 100, 100, 100, 0, null], z: 'a2' }));
      addItem(
        doc,
        makeItem({
          id: id('C'),
          t: 'connector',
          z: 'a3',
          c: {
            a: { i: id('A'), s: 'r', o: 0.5, pt: [160, 135] },
            b: { i: id('B'), s: 'l', o: 0.5, pt: [600, 150] },
          },
        }),
      );
      return doc;
    }

    function fork(source: Y.Doc): Y.Doc {
      const copy = new Y.Doc();
      Y.applyUpdate(copy, Y.encodeStateAsUpdate(source));
      return copy;
    }

    function danglingReferences(doc: Y.Doc): string[] {
      const items = readAllItems(doc);
      const ids = new Set(items.map((item) => item.id));
      const bad: string[] = [];
      for (const item of items) {
        const parent = item.g[5];
        if (parent !== null && !ids.has(parent)) bad.push(`${item.id} -> ${parent}`);
        for (const key of ['a', 'b']) {
          const end = parseEndpoint(item.c?.[key]);
          if (end && isAttachedEndpoint(end) && !ids.has(end.i))
            bad.push(`${item.id}.${key} -> ${end.i}`);
        }
      }
      return bad;
    }

    it('converge to the same document whatever the update order', () => {
      const origin = base();
      const baseVector = Y.encodeStateVector(origin);
      const peer2 = fork(origin);
      const peer3 = fork(origin);
      // Peer 2 deletes the frame (keeping the child) and B; peer 3 moves the child inside the
      // frame and connects a new connector to B, neither seeing the other's change.
      deleteItems(peer2, [id('F'), id('B')], { frameChildren: 'keep' });
      setGeometry(peer3, id('A'), [20, 20, 50, 50, 0, id('F')]);
      addItem(
        peer3,
        makeItem({
          id: id('D'),
          t: 'connector',
          z: 'a4',
          c: { a: { i: id('B'), s: 't', o: 0.5, pt: [650, 100] }, b: { x: 700, y: 20 } },
        }),
      );
      const update2 = Y.encodeStateAsUpdate(peer2, baseVector);
      const update3 = Y.encodeStateAsUpdate(peer3, baseVector);

      const replicaX = fork(origin);
      const replicaY = fork(origin);
      Y.applyUpdate(replicaX, update2);
      Y.applyUpdate(replicaX, update3);
      Y.applyUpdate(replicaY, update3);
      Y.applyUpdate(replicaY, update2);
      expect(itemsJSON(replicaX)).toEqual(itemsJSON(replicaY));

      normalizeBoard(replicaX);
      normalizeBoard(replicaY);
      expect(itemsJSON(replicaX)).toEqual(itemsJSON(replicaY));
      expect(danglingReferences(replicaX)).toEqual([]);
      expect(danglingReferences(replicaY)).toEqual([]);
      expect(endpoint(replicaX, 'D', 'a')).toEqual({
        x: 650,
        y: 100,
        was: { i: id('B'), s: 't', o: 0.5 },
      });
      // Whichever geometry of A won, A is not left pointing at the deleted frame.
      expect(readItem(replicaX, id('A'))?.g[5]).toBeNull();
      expect(normalizeBoard(replicaX)).toBe(false);
      expect(normalizeBoard(replicaY)).toBe(false);
    });

    it('stay equal when each replica normalizes on its own and they sync afterwards', () => {
      const origin = base();
      const peer2 = fork(origin);
      const peer3 = fork(origin);
      getItems(peer2).delete(id('F'));
      getItems(peer3).delete(id('B'));
      connectPeers(origin, peer2, peer3);
      normalizeBoard(origin);
      normalizeBoard(peer2);
      normalizeBoard(peer3);
      connectPeers(origin, peer2, peer3);
      expect(itemsJSON(peer2)).toEqual(itemsJSON(origin));
      expect(itemsJSON(peer3)).toEqual(itemsJSON(origin));
      expect(danglingReferences(origin)).toEqual([]);
      expect(readItem(origin, id('A'))?.g).toEqual([10, 10, 50, 50, 0, null]);
      expect(endpoint(origin, 'C', 'b')).toEqual({
        x: 600,
        y: 150,
        was: { i: id('B'), s: 'l', o: 0.5 },
      });
      for (const doc of [origin, peer2, peer3]) expect(normalizeBoard(doc)).toBe(false);
    });
  });
});
