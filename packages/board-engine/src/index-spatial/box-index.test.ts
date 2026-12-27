import { describe, expect, it } from 'vitest';
import { createRng } from '../testing/index.ts';
import { BoxIndex } from './box-index.ts';
import type { Box } from './box-index.ts';

interface Item extends Box {
  id: number;
}

function randomItems(count: number, seed: number, spread = 1000, maxSize = 60): Item[] {
  const rng = createRng(seed);
  const items: Item[] = [];
  for (let id = 0; id < count; id += 1) {
    const minX = rng() * spread;
    const minY = rng() * spread;
    items.push({ id, minX, minY, maxX: minX + rng() * maxSize, maxY: minY + rng() * maxSize });
  }
  return items;
}

function overlaps(a: Box, b: Box): boolean {
  return a.minX <= b.maxX && a.maxX >= b.minX && a.minY <= b.maxY && a.maxY >= b.minY;
}

function ids(items: readonly Item[]): number[] {
  return items.map((item) => item.id).sort((a, b) => a - b);
}

function brute(items: readonly Item[], box: Box): number[] {
  return ids(items.filter((item) => overlaps(item, box)));
}

function queries(count: number, seed: number): Box[] {
  const rng = createRng(seed);
  const boxes: Box[] = [];
  for (let i = 0; i < count; i += 1) {
    const minX = rng() * 1100 - 50;
    const minY = rng() * 1100 - 50;
    const size = rng() < 0.2 ? 400 : rng() * 80;
    boxes.push({ minX, minY, maxX: minX + size, maxY: minY + size * rng() });
  }
  return boxes;
}

describe('BoxIndex', () => {
  it('is empty at first', () => {
    const tree = new BoxIndex<Item>();
    expect(tree.size).toBe(0);
    expect(tree.all()).toEqual([]);
    expect(tree.search({ minX: 0, minY: 0, maxX: 10, maxY: 10 })).toEqual([]);
    expect(tree.collides({ minX: 0, minY: 0, maxX: 10, maxY: 10 })).toBe(false);
    expect(tree.bounds()).toBeUndefined();
    expect(tree.checkInvariants()).toEqual([]);
  });

  it('counts touching boxes as intersecting', () => {
    const tree = new BoxIndex<Item>();
    tree.insert({ id: 1, minX: 0, minY: 0, maxX: 10, maxY: 10 });
    expect(tree.collides({ minX: 10, minY: 10, maxX: 20, maxY: 20 })).toBe(true);
    expect(tree.collides({ minX: 10.5, minY: 0, maxX: 20, maxY: 20 })).toBe(false);
  });

  it('equals brute force after one-by-one inserts', () => {
    const items = randomItems(1500, 1);
    const tree = new BoxIndex<Item>();
    for (const item of items) tree.insert(item);
    expect(tree.size).toBe(1500);
    expect(tree.checkInvariants()).toEqual([]);
    for (const box of queries(300, 2)) {
      expect(ids(tree.search(box))).toEqual(brute(items, box));
      expect(tree.collides(box)).toBe(brute(items, box).length > 0);
    }
    expect(ids(tree.all())).toEqual(ids(items));
  });

  it('equals brute force after a bulk load', () => {
    for (const [count, max] of [
      [5, 9],
      [100, 9],
      [3000, 9],
      [777, 5],
      [4000, 16],
    ] as const) {
      const items = randomItems(count, count);
      const tree = new BoxIndex<Item>(max).load(items);
      expect(tree.size).toBe(count);
      expect(tree.checkInvariants()).toEqual([]);
      for (const box of queries(120, count + 1)) {
        expect(ids(tree.search(box))).toEqual(brute(items, box));
      }
    }
  });

  it('keeps working after load followed by inserts, and loads into a non-empty tree', () => {
    const first = randomItems(500, 31);
    const second = randomItems(500, 32).map((item) => ({ ...item, id: item.id + 500 }));
    const third = randomItems(30, 33).map((item) => ({ ...item, id: item.id + 1000 }));
    const tree = new BoxIndex<Item>().load(first);
    for (const item of second) tree.insert(item);
    tree.load(third);
    const all = [...first, ...second, ...third];
    expect(tree.size).toBe(all.length);
    expect(tree.checkInvariants()).toEqual([]);
    for (const box of queries(150, 34)) expect(ids(tree.search(box))).toEqual(brute(all, box));
  });

  it('removes items and stays equal to brute force', () => {
    const items = randomItems(1200, 41);
    const tree = new BoxIndex<Item>().load(items);
    const rng = createRng(42);
    let live = [...items];
    for (let round = 0; round < 4; round += 1) {
      const doomed = live.filter(() => rng() < 0.25);
      for (const item of doomed) expect(tree.remove(item)).toBe(true);
      const gone = new Set(doomed.map((item) => item.id));
      live = live.filter((item) => !gone.has(item.id));
      expect(tree.size).toBe(live.length);
      expect(tree.checkInvariants()).toEqual([]);
      for (const box of queries(80, 43 + round)) {
        expect(ids(tree.search(box))).toEqual(brute(live, box));
      }
    }
    expect(tree.remove({ id: -1, minX: 0, minY: 0, maxX: 1, maxY: 1 })).toBe(false);
  });

  it('uses the equality function to find an item by a copy of its box', () => {
    const tree = new BoxIndex<Item>();
    const item = { id: 7, minX: 1, minY: 1, maxX: 5, maxY: 5 };
    tree.insert(item);
    const copy = { ...item };
    expect(tree.remove(copy)).toBe(false);
    expect(tree.remove(copy, (a, b) => a.id === b.id)).toBe(true);
    expect(tree.size).toBe(0);
  });

  it('supports interleaved inserts, removes and moves against brute force', () => {
    const rng = createRng(51);
    const tree = new BoxIndex<Item>(6);
    const live: Item[] = [];
    let next = 0;
    for (let step = 0; step < 3000; step += 1) {
      const roll = rng();
      if (roll < 0.5 || live.length === 0) {
        const minX = rng() * 800;
        const minY = rng() * 800;
        const item = { id: next, minX, minY, maxX: minX + rng() * 50, maxY: minY + rng() * 50 };
        next += 1;
        tree.insert(item);
        live.push(item);
      } else if (roll < 0.75) {
        const index = Math.floor(rng() * live.length);
        const item = live[index];
        if (!item) continue;
        expect(tree.remove(item)).toBe(true);
        live.splice(index, 1);
      } else {
        const index = Math.floor(rng() * live.length);
        const item = live[index];
        if (!item) continue;
        tree.remove(item);
        const moved = { ...item, minX: item.minX + 30, maxX: item.maxX + 30 };
        tree.insert(moved);
        live[index] = moved;
      }
      if (step % 250 === 0) {
        expect(tree.checkInvariants()).toEqual([]);
        for (const box of queries(10, step))
          expect(ids(tree.search(box))).toEqual(brute(live, box));
      }
    }
    expect(tree.size).toBe(live.length);
    expect(tree.checkInvariants()).toEqual([]);
  });

  it('handles many identical boxes and degenerate points', () => {
    const tree = new BoxIndex<Item>();
    const items: Item[] = [];
    for (let id = 0; id < 200; id += 1) items.push({ id, minX: 5, minY: 5, maxX: 5, maxY: 5 });
    for (const item of items) tree.insert(item);
    expect(tree.checkInvariants()).toEqual([]);
    expect(tree.search({ minX: 5, minY: 5, maxX: 5, maxY: 5 })).toHaveLength(200);
    for (const item of items) expect(tree.remove(item)).toBe(true);
    expect(tree.size).toBe(0);
    expect(tree.all()).toEqual([]);
  });

  it('reports bounds and clears', () => {
    const tree = new BoxIndex<Item>().load(randomItems(50, 61));
    const all = tree.all();
    const bounds = tree.bounds();
    expect(bounds?.minX).toBe(Math.min(...all.map((item) => item.minX)));
    expect(bounds?.maxY).toBe(Math.max(...all.map((item) => item.maxY)));
    tree.clear();
    expect(tree.size).toBe(0);
    expect(tree.bounds()).toBeUndefined();
    tree.insert({ id: 1, minX: 0, minY: 0, maxX: 1, maxY: 1 });
    expect(tree.size).toBe(1);
  });
});
