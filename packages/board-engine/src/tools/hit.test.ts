import { describe, expect, it, vi } from 'vitest';
import type { Point } from '../geometry/rect.ts';
import { createBoardDoc } from '../model/doc.ts';
import { addItem, resolveWorldRect } from '../model/items.ts';
import type { Geometry, ItemType } from '../model/types.ts';
import { makeItem } from '../testing/index.ts';
import { makeStore } from '../store/fixtures.ts';
import type { BoardStore } from '../store/store.ts';
import { hitItem } from './hit.ts';
import type { HitFilter } from './hit.ts';

const FRAME_BORDER = 8;
const FRAME_TITLE = 28;

// The frame walk as it was before the index took over: every frame, topmost first.
function oldFrameHit(store: BoardStore, point: Point, filter: HitFilter): string | undefined {
  const zoom = store.viewport.zoom;
  const border = FRAME_BORDER / zoom;
  const title = FRAME_TITLE / zoom;
  const items = store.sortedItems();
  for (let index = items.length - 1; index >= 0; index -= 1) {
    const item = items[index];
    if (item?.t !== 'frame' || filter.exclude?.has(item.id) === true) continue;
    const rect = resolveWorldRect(store.items(), item.id);
    if (!rect) continue;
    const inOuter =
      point.x >= rect.x - border &&
      point.x <= rect.x + rect.w + border &&
      point.y >= rect.y - title &&
      point.y <= rect.y + rect.h + border;
    if (!inOuter) continue;
    const inInner =
      point.x > rect.x + border &&
      point.x < rect.x + rect.w - border &&
      point.y > rect.y &&
      point.y < rect.y + rect.h - border;
    const inTitle = point.y < rect.y && point.x >= rect.x && point.x <= rect.x + rect.w;
    if (!inInner || inTitle) return item.id;
  }
  return undefined;
}

interface Spec {
  id: string;
  g: Geometry;
  z: string;
  t?: ItemType;
}

function storeWith(specs: readonly Spec[], zoom = 1): BoardStore {
  const doc = createBoardDoc();
  for (const spec of specs) {
    addItem(doc, makeItem({ id: spec.id, t: spec.t ?? 'frame', g: spec.g, z: spec.z }), 'setup');
  }
  const { store } = makeStore(1, doc);
  store.setViewport({ x: 0, y: 0, zoom });
  return store;
}

function expectSameAsOldWalk(
  store: BoardStore,
  xs: readonly number[],
  ys: readonly number[],
  filter: HitFilter = {},
): number {
  let hits = 0;
  for (const x of xs) {
    for (const y of ys) {
      const expected = oldFrameHit(store, { x, y }, filter);
      expect(hitItem(store, { x, y }, filter), `(${String(x)}, ${String(y)})`).toBe(expected);
      if (expected !== undefined) hits += 1;
    }
  }
  return hits;
}

function range(from: number, to: number, step: number): number[] {
  const values: number[] = [];
  for (let value = from; value <= to; value += step) values.push(value);
  return values;
}

describe('hitItem frames', () => {
  const frame: Spec = { id: 'frame0000001', g: [100, 100, 400, 300, 0, null], z: 'a0' };

  it('picks a frame by its border band and title strip, not by its body', () => {
    const store = storeWith([frame]);
    expect(hitItem(store, { x: 103, y: 250 })).toBe(frame.id);
    expect(hitItem(store, { x: 497, y: 250 })).toBe(frame.id);
    expect(hitItem(store, { x: 300, y: 395 })).toBe(frame.id);
    expect(hitItem(store, { x: 300, y: 90 })).toBe(frame.id);
    expect(hitItem(store, { x: 300, y: 250 })).toBeUndefined();
    expect(hitItem(store, { x: 91, y: 250 })).toBeUndefined();
    expect(hitItem(store, { x: 300, y: 60 })).toBeUndefined();
    expect(hitItem(store, { x: 900, y: 900 })).toBeUndefined();
  });

  it('scales the band with the zoom', () => {
    const store = storeWith([frame], 0.5);
    // 8 px at zoom 0.5 is 16 world units, 28 px is 56.
    expect(hitItem(store, { x: 90, y: 250 })).toBe(frame.id);
    expect(hitItem(store, { x: 300, y: 50 })).toBe(frame.id);
    expect(hitItem(store, { x: 300, y: 250 })).toBeUndefined();
  });

  it('returns the highest (z, id) of overlapping frames and honours exclude', () => {
    const low: Spec = { id: 'frame0000001', g: [0, 0, 400, 300, 0, null], z: 'a0' };
    const high: Spec = { id: 'frame0000002', g: [0, 0, 400, 300, 0, null], z: 'a1' };
    const store = storeWith([low, high]);
    expect(hitItem(store, { x: 200, y: -10 })).toBe(high.id);
    expect(hitItem(store, { x: 200, y: -10 }, { exclude: new Set([high.id]) })).toBe(low.id);
    expect(
      hitItem(store, { x: 200, y: -10 }, { exclude: new Set([high.id, low.id]) }),
    ).toBeUndefined();
    const tied = storeWith([
      { ...low, z: 'a5' },
      { ...high, z: 'a5' },
    ]);
    expect(hitItem(tied, { x: 200, y: -10 })).toBe(high.id);
  });

  it('reads candidates from the index and never walks every item', () => {
    const store = storeWith([
      frame,
      { id: 'stick0000001', t: 'sticky', g: [800, 800, 50, 50, 0, null], z: 'a1' },
    ]);
    const search = vi.spyOn(store.index, 'search');
    const sorted = vi.spyOn(store, 'sortedItems');
    expect(hitItem(store, { x: 103, y: 250 })).toBe(frame.id);
    expect(hitItem(store, { x: 1500, y: 1500 })).toBeUndefined();
    expect(search).toHaveBeenCalled();
    expect(sorted).not.toHaveBeenCalled();
  });

  it('still prefers a non-frame item under the point', () => {
    const store = storeWith([
      frame,
      { id: 'stick0000001', t: 'sticky', g: [200, 200, 50, 50, 0, null], z: 'a1' },
    ]);
    expect(hitItem(store, { x: 210, y: 210 })).toBe('stick0000001');
  });
});

describe('hitItem frames equal the old walk', () => {
  const overlapping: Spec[] = [
    { id: 'frame0000001', g: [0, 0, 300, 200, 0, null], z: 'a0' },
    { id: 'frame0000002', g: [150, 50, 300, 200, 0, null], z: 'a1' },
    { id: 'frame0000003', g: [100, 120, 200, 300, 0, null], z: 'a2' },
  ];

  it('around three overlapping unrotated frames at zoom 1 and 0.5', () => {
    for (const zoom of [1, 0.5]) {
      const store = storeWith(overlapping, zoom);
      const hits = expectSameAsOldWalk(store, range(-50, 500, 7), range(-80, 450, 7));
      expect(hits).toBeGreaterThan(100);
      const excluded = new Set(['frame0000003']);
      expectSameAsOldWalk(store, range(-50, 500, 13), range(-80, 450, 13), { exclude: excluded });
    }
  });

  it('around a 1000x100 frame rotated 90 degrees', () => {
    for (const zoom of [1, 0.5]) {
      const store = storeWith(
        [{ id: 'frame0000001', g: [0, 0, 1000, 100, 90, null], z: 'a0' }],
        zoom,
      );
      expectSameAsOldWalk(store, range(-60, 1100, 25), range(-120, 180, 10));
      expect(hitItem(store, { x: 565, y: -10 })).toBe('frame0000001');
      expect(hitItem(store, { x: 565, y: -10 })).toBe(oldFrameHit(store, { x: 565, y: -10 }, {}));
    }
  });

  it('around a frame rotated 30 degrees beside an unrotated one', () => {
    for (const zoom of [1, 0.5]) {
      const store = storeWith(
        [
          { id: 'frame0000001', g: [0, 0, 400, 300, 30, null], z: 'a0' },
          { id: 'frame0000002', g: [200, 100, 300, 300, 0, null], z: 'a1' },
        ],
        zoom,
      );
      const hits = expectSameAsOldWalk(store, range(-80, 520, 10), range(-80, 420, 10));
      expect(hits).toBeGreaterThan(50);
    }
  });
});
