import { CANVAS_MODE_ITEMS, CANVAS_MODE_ZOOM } from '@wrapt/board-engine';
import { describe, expect, it, vi } from 'vitest';
import { computeVisible, CULL_MARGIN_PX, sameVisible } from './visible';
import { itemId, makeBoardStore, type TestItem } from './test-support';

const SIZE = { width: 1000, height: 600 };

/** `count` stickies in a grid inside the first screen. */
function crowd(count: number): TestItem[] {
  return Array.from({ length: count }, (_, i) => ({
    n: i + 1,
    x: (i % 40) * 24,
    y: Math.floor(i / 40) * 24,
    w: 20,
    h: 20,
  }));
}

describe('culling by the spatial index (BD3 T3)', () => {
  it('mounts only the items that intersect the viewport and its margin', () => {
    const store = makeBoardStore([
      { n: 1, x: 100, y: 100 },
      { n: 2, x: SIZE.width + CULL_MARGIN_PX - 150, y: 100 },
      { n: 3, x: SIZE.width + CULL_MARGIN_PX + 50, y: 100 },
      { n: 4, x: 5000, y: 5000 },
    ]);
    const { ids, count } = computeVisible(store, SIZE);
    expect(ids).toEqual([itemId(1), itemId(2)]);
    // Item 2 is only in the margin: it is mounted but it is not "in the viewport".
    expect(count).toBe(1);
  });

  it('follows a pan', () => {
    const store = makeBoardStore([
      { n: 1, x: 100, y: 100 },
      { n: 4, x: 5000, y: 5000 },
    ]);
    store.setViewport({ x: -4900, y: -4900, zoom: 1 });
    expect(computeVisible(store, SIZE).ids).toEqual([itemId(4)]);
  });

  it('mounts in stacking order, connectors and the V1 kinds included', () => {
    const store = makeBoardStore([
      { n: 1, t: 'frame', x: 0, y: 0, w: 400, h: 300 },
      { n: 2, x: 50, y: 50 },
      { n: 3, t: 'text', x: 200, y: 50 },
      {
        n: 4,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 10, y: 10 }, b: { x: 300, y: 300 }, shape: 'straight' },
      },
      { n: 5, t: 'file', x: 60, y: 60 },
    ]);
    expect(computeVisible(store, SIZE).ids).toEqual([
      itemId(1),
      itemId(2),
      itemId(3),
      itemId(4),
      itemId(5),
    ]);
  });

  it('culls a connector by the bounds of its route, and does not count it for canvas mode', () => {
    const store = makeBoardStore([
      { n: 1, x: 100, y: 100 },
      { n: 2, x: 6000, y: 6000 },
      {
        n: 3,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 5000, y: 5000 }, b: { x: 5200, y: 5000 }, shape: 'straight' },
      },
      {
        n: 4,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 120, y: 120 }, b: { x: 300, y: 120 }, shape: 'straight' },
      },
    ]);
    const visible = computeVisible(store, SIZE);
    expect(visible.ids).toEqual([itemId(1), itemId(4)]);
    expect(visible.count).toBe(1);
  });

  it('switches to canvas mode above 400 items in the viewport, not at 400', () => {
    const at400 = makeBoardStore(crowd(CANVAS_MODE_ITEMS));
    expect(computeVisible(at400, SIZE)).toMatchObject({ canvas: false, count: CANVAS_MODE_ITEMS });
    expect(computeVisible(at400, SIZE).ids).toHaveLength(CANVAS_MODE_ITEMS);
    const above = makeBoardStore(crowd(CANVAS_MODE_ITEMS + 1));
    const result = computeVisible(above, SIZE);
    expect(result.canvas).toBe(true);
    expect(result.ids).toEqual([]);
  });

  it('switches to canvas mode below 30% zoom, not at 30%', () => {
    const store = makeBoardStore([{ n: 1, x: 10, y: 10 }]);
    store.setViewport({ x: 0, y: 0, zoom: CANVAS_MODE_ZOOM });
    expect(computeVisible(store, SIZE).canvas).toBe(false);
    store.setViewport({ x: 0, y: 0, zoom: CANVAS_MODE_ZOOM - 0.01 });
    expect(computeVisible(store, SIZE).canvas).toBe(true);
  });

  it('compares two sets', () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0 }]);
    const a = computeVisible(store, SIZE);
    expect(sameVisible(a, computeVisible(store, SIZE))).toBe(true);
    store.setViewport({ x: -5000, y: 0, zoom: 1 });
    expect(sameVisible(a, computeVisible(store, SIZE))).toBe(false);
  });
});

describe('spatial index first (PF-31)', () => {
  it('does not walk every item to find the visible ones', () => {
    const store = makeBoardStore([
      { n: 1, x: 100, y: 100 },
      { n: 2, x: 5000, y: 5000 },
      { n: 3, x: 200, y: 100 },
    ]);
    const all = vi.spyOn(store, 'sortedItems');
    expect(computeVisible(store, SIZE).ids).toEqual([itemId(1), itemId(3)]);
    expect(all).not.toHaveBeenCalled();
  });
});
