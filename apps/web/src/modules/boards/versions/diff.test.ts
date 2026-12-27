import type { BoardItem } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { boardItem, itemId } from '../canvas/test-support';
import { changedFields, deepEqual, diffItems, isIdentical, itemName } from './diff';

const sticky = (n: number, over: Partial<BoardItem> = {}): BoardItem =>
  boardItem({ t: 'sticky', id: itemId(n), text: `note ${String(n)}`, ...over });

describe('diffItems (BD7c1 B3)', () => {
  it('lists an item only in B as added and only in A as removed', () => {
    const diff = diffItems([sticky(1), sticky(2)], [sticky(2), sticky(3)]);
    expect(diff.added.map((i) => i.id)).toEqual([itemId(3)]);
    expect(diff.removed.map((i) => i.id)).toEqual([itemId(1)]);
    expect(diff.changed).toEqual([]);
    expect(diff.unchanged.map((i) => i.id)).toEqual([itemId(2)]);
  });

  it('names the changed fields, comparing deeply', () => {
    const a = sticky(1, { s: { color: 'yellow', nested: { a: 1, b: [1, 2] } } });
    const b = sticky(1, {
      g: [10, 0, 150, 150, 0, null],
      text: 'edited',
      s: { color: 'yellow', nested: { b: [1, 2], a: 1 } },
    });
    const diff = diffItems([a], [b]);
    expect(diff.changed).toHaveLength(1);
    expect(diff.changed[0]?.fields).toEqual(['position and size', 'text']);
    expect(diff.changed[0]?.before).toBe(a);
    expect(diff.changed[0]?.after).toBe(b);
  });

  it('sees a style, content, lock, order and presentation change but not author or time', () => {
    const base = sticky(1);
    expect(changedFields(base, { ...base, s: { color: 'pink' } })).toEqual(['style']);
    expect(changedFields(base, { ...base, d: { title: 'x' } })).toEqual(['content']);
    expect(changedFields(base, { ...base, lock: true })).toEqual(['lock']);
    expect(changedFields(base, { ...base, z: 'b9' })).toEqual(['stacking order']);
    expect(changedFields(base, { ...base, pr: 'slide-2' })).toEqual(['presentation']);
    expect(changedFields(base, { ...base, by: 'user:other', ts: 9, up: 9 })).toEqual([]);
  });

  it('reports a bring-forward as a change, not as identical', () => {
    const a = [sticky(1, { z: 'a0' }), sticky(2, { z: 'a1' })];
    const b = [sticky(1, { z: 'a2' }), sticky(2, { z: 'a1' })];
    const diff = diffItems(a, b);
    expect(isIdentical(diff)).toBe(false);
    expect(diff.changed.map((c) => c.fields)).toEqual([['stacking order']]);
  });

  it('reports identical versions as unchanged', () => {
    const items = [sticky(1), sticky(2)];
    const diff = diffItems(
      items,
      items.map((i) => ({ ...i })),
    );
    expect(isIdentical(diff)).toBe(true);
    expect(diff.unchanged).toHaveLength(2);
  });

  it('compares a version with the current board (empty current removes everything)', () => {
    const diff = diffItems([sticky(1), sticky(2)], []);
    expect(diff.removed).toHaveLength(2);
    expect(isIdentical(diff)).toBe(false);
    expect(isIdentical(diffItems([], []))).toBe(true);
  });

  it('deepEqual treats key order as irrelevant and arrays as ordered', () => {
    expect(deepEqual({ a: 1, b: { c: 2 } }, { b: { c: 2 }, a: 1 })).toBe(true);
    expect(deepEqual([1, 2], [2, 1])).toBe(false);
    expect(deepEqual({ a: undefined }, {})).toBe(false);
    expect(deepEqual(null, {})).toBe(false);
  });
});

describe('itemName', () => {
  const face = () => ({ available: true, title: 'Pricing page' });
  it('uses text, then the live card title, never an id', () => {
    expect(itemName(sticky(1, { text: 'Risks\nmore' }), face)).toBe('Risks');
    expect(itemName(boardItem({ t: 'sticky', id: itemId(2) }), face)).toBe('Sticky note');
    const card = boardItem({ t: 'ref_card', id: itemId(3), d: { ref: 'T-42', title: 'Stale' } });
    expect(itemName(card, face)).toBe('Pricing page');
    const hidden = itemName(card, () => ({ available: false, title: '' }));
    expect(hidden).toBe('Unavailable card');
    expect(hidden).not.toContain('T-42');
  });
});
