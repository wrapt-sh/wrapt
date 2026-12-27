import { describe, expect, it } from 'vitest';
import { focusItem, itemIdFromHash } from './focus-item';
import { fakeUi, itemId, makeBoardStore } from './test-support';

describe('item links (BD3 T7)', () => {
  it('reads the item id out of the hash of a board link', () => {
    expect(itemIdFromHash('bd0000000001')).toBe('bd0000000001');
    expect(itemIdFromHash('#bd0000000001')).toBe('bd0000000001');
    expect(itemIdFromHash('')).toBeUndefined();
    expect(itemIdFromHash('#')).toBeUndefined();
    expect(itemIdFromHash(undefined)).toBeUndefined();
    expect(itemIdFromHash('not a valid id!')).toBeUndefined();
  });

  it('selects the item and brings it to the middle of the canvas at a readable zoom', () => {
    const store = makeBoardStore([
      { n: 1, x: 0, y: 0 },
      { n: 2, x: 3000, y: 2000, w: 200, h: 100 },
    ]);
    const ui = fakeUi(store);
    expect(focusItem(ui, itemId(2))).toBe(true);
    expect(store.selection).toEqual([itemId(2)]);
    const { x, y, zoom } = store.viewport;
    expect(zoom).toBeGreaterThan(0.2);
    expect(zoom).toBeLessThanOrEqual(1);
    // The item's centre is the canvas's centre (1440 x 900 by default).
    expect(3100 * zoom + x).toBeCloseTo(720, 5);
    expect(2050 * zoom + y).toBeCloseTo(450, 5);
  });

  it('says false for an item that is not on the board and leaves the view alone', () => {
    const store = makeBoardStore([{ n: 1, x: 0, y: 0 }]);
    const ui = fakeUi(store);
    const before = store.viewport;
    expect(focusItem(ui, 'bd9999999999')).toBe(false);
    expect(store.viewport).toEqual(before);
    expect(store.selection).toEqual([]);
  });

  it('selects a frame too, now that every item type is interactive', () => {
    const store = makeBoardStore([
      { n: 1, t: 'frame', x: 500, y: 500, w: 400, h: 300, d: { title: 'Next' } },
    ]);
    const ui = fakeUi(store);
    expect(focusItem(ui, itemId(1))).toBe(true);
    expect(store.selection).toEqual([itemId(1)]);
  });
});
