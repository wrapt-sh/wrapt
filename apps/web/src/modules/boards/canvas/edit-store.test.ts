import { ITEM_KIND_INFO, ITEM_TYPES, type ItemType } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { INTERACTIVE_TYPES, isInteractive, isInteractiveItem } from './edit-store';
import { ITEM_VIEWS } from './ItemLayer';
import { itemId, makeBoardStore } from './test-support';

describe('the interaction filter (BD4 T0, BD7a)', () => {
  it('is derived from the engine kind registry: every interactive kind, nothing else', () => {
    const expected = ITEM_TYPES.filter((type) => ITEM_KIND_INFO[type].interactive);
    expect([...INTERACTIVE_TYPES].sort()).toEqual([...expected].sort());
    for (const type of ITEM_TYPES) expect(isInteractive(type), type).toBe(true);
    expect(isInteractiveItem(undefined)).toBe(false);
  });

  it('lists the V1 kinds beside the older ones', () => {
    for (const type of ['stroke', 'table', 'embed', 'file'] as const) {
      expect(INTERACTIVE_TYPES).toContain(type);
    }
  });

  it('has a view for every kind that is drawn as a box (connectors are their own layer)', () => {
    for (const type of ITEM_TYPES) {
      if (type === 'connector') continue;
      expect(ITEM_VIEWS[type], type).toBeDefined();
    }
  });

  it('does not treat a type outside the registry as interactive', () => {
    const unknown: string = 'mind_map';
    expect(isInteractive(unknown as ItemType)).toBe(false);
  });

  it('keeps every kind in the selection, the V1 kinds included', () => {
    const store = makeBoardStore([
      { n: 1, x: 0, y: 0 },
      { n: 2, t: 'frame', x: 300, y: 0, w: 400, h: 300 },
      {
        n: 3,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 10, y: 400 }, b: { x: 300, y: 400 }, shape: 'straight' },
      },
      { n: 4, t: 'ref_card', x: 800, y: 0, d: { ref: 'T-205' } },
      { n: 5, t: 'file', x: 0, y: 600 },
      { n: 6, t: 'table', x: 300, y: 600 },
      { n: 7, t: 'stroke', x: 600, y: 600 },
      { n: 8, t: 'embed', x: 900, y: 600, d: { url: 'https://docs.example/a' } },
    ]);
    store.select([1, 2, 3, 4, 5, 6, 7, 8].map(itemId));
    expect(store.selection).toHaveLength(8);
  });

  it('keeps every item in the document whatever the selection', () => {
    const store = makeBoardStore([
      { n: 1, t: 'file', x: 0, y: 0 },
      { n: 2, t: 'table', x: 300, y: 0 },
    ]);
    store.select([itemId(1), itemId(2)]);
    expect(store.sortedItems().map((item) => item.t)).toEqual(['file', 'table']);
  });
});
