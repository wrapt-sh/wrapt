import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { createBoardDoc } from './model/doc.ts';
import { addItem, readAllItems, readItem, reparent } from './model/items.ts';
import { normalizeBoard } from './model/normalize.ts';
import { isAttachedEndpoint, parseEndpoint } from './model/types.ts';
import type { BoardItem } from './model/types.ts';
import {
  createConnector,
  moveItems,
  removeItems,
  resizeItem,
  setItemStyle,
  setItemText,
} from './store/commands.ts';
import { USER, cloneDoc, id, makeStore, must } from './store/fixtures.ts';
import type { TestStore } from './store/fixtures.ts';
import type { BoardStore } from './store/store.ts';
import { connectPeers, createRng, itemsJSON, makeItem } from './testing/index.ts';

/*
 * Seeded random concurrent scripts (plan section 5 T9, review minor 2): each peer edits its own
 * replica with the real commands while disconnected, then the replicas sync, the normalizer runs
 * on each and they sync again. Every scenario asserts (a) identical replicas, (b) no dangling
 * references and (c) the outcome the merge rules promise.
 */

const SEEDS = Array.from({ length: 60 }, (_, index) => index + 1);
const PEER_COUNTS = [2, 3] as const;
const SETUP = 'setup';

type Rand = () => number;

function int(rand: Rand, min: number, max: number): number {
  return min + Math.floor(rand() * (max - min + 1));
}

/** The shared starting board: frame F with child C, roots A and B, connector K (A to B), text S. */
function baseBoard(): Y.Doc {
  const doc = createBoardDoc();
  const spec = (o: Parameters<typeof makeItem>[0]): ReturnType<typeof makeItem> =>
    makeItem({ by: USER, ...o });
  addItem(doc, spec({ id: id('F'), t: 'frame', g: [0, 0, 400, 400, 0, null], z: 'a0' }), SETUP);
  addItem(doc, spec({ id: id('C'), g: [50, 50, 100, 100, 0, id('F')], z: 'a1' }), SETUP);
  addItem(doc, spec({ id: id('A'), g: [500, 0, 100, 100, 0, null], z: 'a2' }), SETUP);
  addItem(doc, spec({ id: id('B'), g: [700, 0, 100, 100, 0, null], z: 'a3' }), SETUP);
  addItem(
    doc,
    spec({ id: id('S'), g: [500, 300, 150, 150, 0, null], z: 'a4', text: 'hello' }),
    SETUP,
  );
  addItem(
    doc,
    spec({
      id: id('K'),
      t: 'connector',
      g: [600, 50, 100, 0, 0, null],
      z: 'a5',
      c: {
        a: { i: id('A'), s: 'r', o: 0.5, pt: [600, 50] },
        b: { i: id('B'), s: 'l', o: 0.5, pt: [700, 50] },
        shape: 'straight',
      },
    }),
    SETUP,
  );
  return doc;
}

interface Peers {
  stores: BoardStore[];
  tests: TestStore[];
  docs: Y.Doc[];
}

function makePeers(seed: number, count: number): Peers {
  const first = baseBoard();
  const docs = [first, ...Array.from({ length: count - 1 }, () => cloneDoc(first))];
  const tests = docs.map((doc, index) => makeStore(seed * 10 + index + 1, doc));
  return { docs, tests, stores: tests.map((test) => test.store) };
}

function peer(peers: Peers, index: number): BoardStore {
  return must(peers.stores[index]);
}

// Deep JSON with sorted keys: replicas may list the same map keys in a different order.
function canonical(value: unknown): string {
  return JSON.stringify(value, (_key, inner: unknown) => {
    if (typeof inner !== 'object' || inner === null || Array.isArray(inner)) return inner;
    const entries = Object.entries(inner as Record<string, unknown>);
    return Object.fromEntries(entries.sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)));
  });
}

/** Sync, normalize each replica, sync again, and return the resulting items by id. */
function settle(peers: Peers): Map<string, BoardItem> {
  connectPeers(...peers.docs);
  for (const doc of peers.docs) normalizeBoard(doc);
  connectPeers(...peers.docs);
  const reference = canonical(itemsJSON(must(peers.docs[0])));
  peers.docs.forEach((doc) => {
    expect(canonical(itemsJSON(doc))).toBe(reference);
  });
  const items = readAllItems(must(peers.docs[0]));
  const byId = new Map(items.map((item) => [item.id, item]));
  for (const item of items) {
    const parent = item.g[5];
    if (parent !== null) expect(byId.get(parent)?.t).toBe('frame');
    if (item.t !== 'connector') continue;
    for (const key of ['a', 'b'] as const) {
      const end = parseEndpoint(item.c?.[key]);
      expect(end).toBeDefined();
      if (end && isAttachedEndpoint(end)) expect(byId.has(end.i)).toBe(true);
    }
  }
  return byId;
}

function geometryOf(items: Map<string, BoardItem>, name: string): readonly unknown[] {
  return must(items.get(id(name))).g;
}

describe('convergence of concurrent edits', () => {
  for (const count of PEER_COUNTS) {
    describe(`${count.toString()} peers`, () => {
      it('move vs frame move: both survive', () => {
        for (const seed of SEEDS) {
          const rand = createRng(seed);
          const peers = makePeers(seed, count);
          const [fx, fy] = [int(rand, -80, 80), int(rand, -80, 80)];
          const [cx, cy] = [int(rand, -40, 40), int(rand, -40, 40)];
          moveItems(peer(peers, 0), [id('F')], fx, fy);
          moveItems(peer(peers, 1), [id('C')], cx, cy);
          const items = settle(peers);
          expect(geometryOf(items, 'F')).toEqual([fx, fy, 400, 400, 0, null]);
          // The child is frame-relative: the frame move does not disturb the child's own move.
          expect(geometryOf(items, 'C')).toEqual([50 + cx, 50 + cy, 100, 100, 0, id('F')]);
        }
      });

      it('delete vs connect: the new connector survives with a free end', () => {
        for (const seed of SEEDS) {
          const peers = makePeers(seed, count);
          removeItems(peer(peers, 0), [id('B')], { frameChildren: 'delete' });
          const made = [must(createConnector(peer(peers, 1), { i: id('A') }, { i: id('B') }))];
          if (count === 3) {
            made.push(must(createConnector(peer(peers, 2), { i: id('C') }, { i: id('B') })));
          }
          const items = settle(peers);
          expect(items.has(id('B'))).toBe(false);
          for (const connector of made) {
            const end = parseEndpoint(must(items.get(connector)).c?.['b']);
            expect(end && isAttachedEndpoint(end)).toBe(false);
          }
          expect(isAttachedEndpoint(must(parseEndpoint(must(items.get(id('K'))).c?.['b'])))).toBe(
            false,
          );
        }
      });

      it('reparent vs frame delete: the item ends as a root', () => {
        for (const seed of SEEDS) {
          const rand = createRng(seed);
          const peers = makePeers(seed, count);
          const keep = rand() < 0.5;
          removeItems(peer(peers, 0), [id('F')], { frameChildren: keep ? 'keep' : 'delete' });
          reparent(must(peers.docs[1]), id('A'), id('F'));
          const items = settle(peers);
          expect(items.has(id('F'))).toBe(false);
          expect(must(items.get(id('A'))).g[5]).toBeNull();
          expect(items.has(id('C'))).toBe(keep);
          if (keep) expect(must(items.get(id('C'))).g[5]).toBeNull();
        }
      });

      it('resize vs recolour: both survive', () => {
        for (const seed of SEEDS) {
          const rand = createRng(seed);
          const peers = makePeers(seed, count);
          const w = int(rand, 20, 400);
          const h = int(rand, 20, 400);
          resizeItem(peer(peers, 0), id('A'), { x: 500, y: 0, w, h });
          setItemStyle(peer(peers, 1), [id('A')], { fill: 'light_blue' });
          const items = settle(peers);
          const a = must(items.get(id('A')));
          expect([a.g[2], a.g[3]]).toEqual([w, h]);
          expect(a.s['fill']).toBe('light_blue');
        }
      });

      it('move vs resize of one item keeps exactly one whole geometry', () => {
        for (const seed of SEEDS) {
          const rand = createRng(seed);
          const peers = makePeers(seed, count);
          const [dx, dy] = [int(rand, 1, 90), int(rand, 1, 90)];
          const rect = { x: 500, y: 0, w: int(rand, 20, 300), h: int(rand, 20, 300) };
          moveItems(peer(peers, 0), [id('A')], dx, dy);
          resizeItem(peer(peers, 1), id('A'), rect);
          const items = settle(peers);
          const moved = [500 + dx, dy, 100, 100, 0, null];
          const resized = [500, 0, rect.w, rect.h, 0, null];
          const result = [...geometryOf(items, 'A')];
          expect([moved, resized]).toContainEqual(result);
        }
      });

      it('concurrent typing into one sticky merges: every insertion is on every peer', () => {
        for (const seed of SEEDS) {
          const rand = createRng(seed);
          const peers = makePeers(seed, count);
          const base = 'hello';
          const tokens: string[] = [];
          for (let index = 0; index < count; index += 1) {
            const token = `[p${index.toString()}]`;
            tokens.push(token);
            const at = int(rand, 0, base.length);
            setItemText(peer(peers, index), id('S'), base.slice(0, at) + token + base.slice(at));
          }
          const items = settle(peers);
          const text = must(items.get(id('S'))).text;
          for (const token of tokens) expect(text).toContain(token);
          expect(text.replace(/\[p\d\]/g, '')).toBe(base);
          for (const doc of peers.docs) expect(readItem(doc, id('S'))?.text).toBe(text);
        }
      });

      it('restore-like edit (undo) vs edit: the other peer edit survives', () => {
        for (const seed of SEEDS) {
          const rand = createRng(seed);
          const peers = makePeers(seed, count);
          const [dx, dy] = [int(rand, 1, 90), int(rand, 1, 90)];
          // Peer 0 moves A, everyone sees it, then peer 0 undoes while peer 1 edits concurrently.
          moveItems(peer(peers, 0), [id('A')], dx, dy);
          peer(peers, 0).gestureEnd();
          connectPeers(...peers.docs);
          const concurrentMove = rand() < 0.5;
          expect(peer(peers, 0).undo()).toBe(true);
          if (concurrentMove) moveItems(peer(peers, 1), [id('A')], -dx, 7);
          else setItemStyle(peer(peers, 1), [id('A')], { fill: 'light_green' });
          const items = settle(peers);
          const original = [500, 0, 100, 100, 0, null];
          const theirs = [500, dy + 7, 100, 100, 0, null];
          const result = [...geometryOf(items, 'A')];
          if (concurrentMove) {
            expect([original, theirs]).toContainEqual(result);
          } else {
            expect(result).toEqual(original);
            expect(must(items.get(id('A'))).s['fill']).toBe('light_green');
          }
        }
      });
    });
  }
});
