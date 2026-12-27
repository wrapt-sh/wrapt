import { describe, expect, it } from 'vitest';
import { createItem, createStroke, setItemStyle } from '../store/commands.ts';
import { makeStore, must } from '../store/fixtures.ts';
import { BoardIndex } from './board-index.ts';

const WORLD = { x: -1e6, y: -1e6, w: 2e6, h: 2e6 };

function boxes(index: BoardIndex): string[] {
  return index
    .search(WORLD)
    .map((entry) => `${entry.id}:${entry.minX},${entry.minY},${entry.maxX},${entry.maxY}`)
    .sort();
}

const DIAGONAL = [
  { x: 0, y: 0 },
  { x: 100, y: 100 },
];

describe('stroke hit testing in the board index', () => {
  it('hits near the line and misses inside the box away from it', () => {
    const { store } = makeStore();
    const id = must(createStroke(store, { points: DIAGONAL, width: 4 }));
    expect(store.index.hitTest({ x: 50, y: 50 })).toBe(id);
    expect(store.index.hitTest({ x: 50, y: 51 })).toBe(id);
    expect(store.index.hitTest({ x: 90, y: 10 })).toBeUndefined();
    expect(store.index.hitTest({ x: 50, y: 60 })).toBeUndefined();
    expect(store.index.hitTest({ x: 50, y: 60 }, { tolerance: 8 })).toBe(id);
  });

  it('reaches half the line width beyond its box', () => {
    const { store } = makeStore();
    const id = must(createStroke(store, { points: DIAGONAL, width: 4 }));
    expect(store.index.hitTest({ x: -1, y: -1 })).toBe(id);
    expect(store.index.hitTest({ x: -3, y: -3 })).toBeUndefined();
  });

  it('keeps the index equal to a fresh one when the width changes', () => {
    const { store, doc } = makeStore();
    const id = must(createStroke(store, { points: DIAGONAL, width: 2 }));
    setItemStyle(store, [id], { width: 20 });
    const fresh = new BoardIndex(doc);
    try {
      expect(boxes(store.index)).toEqual(boxes(fresh));
    } finally {
      fresh.dispose();
    }
    expect(store.index.hitTest({ x: -7, y: -7 })).toBe(id);
  });

  it('lets a click inside the box but off the line fall through to the item below', () => {
    const { store } = makeStore();
    const sticky = must(createItem(store, 'sticky', { x: 0, y: 0, w: 150, h: 150, frame: null }));
    const stroke = must(createStroke(store, { points: DIAGONAL, width: 4 }));
    expect(store.index.hitTest({ x: 50, y: 50 })).toBe(stroke);
    expect(store.index.hitTest({ x: 90, y: 10 })).toBe(sticky);
  });
});
