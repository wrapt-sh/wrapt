import * as Y from 'yjs';
import { describe, expect, it } from 'vitest';
import { createBoardDoc } from '../model/doc.ts';
import { addItem, readItem } from '../model/items.ts';
import { connectPeers, createRng, itemsJSON, makeItem } from './index.ts';

describe('test kit', () => {
  it('createRng is deterministic and in [0, 1)', () => {
    const a = createRng(5);
    const b = createRng(5);
    for (let n = 0; n < 100; n += 1) {
      const value = a();
      expect(value).toBe(b());
      expect(value).toBeGreaterThanOrEqual(0);
      expect(value).toBeLessThan(1);
    }
    expect(createRng(5)()).not.toBe(createRng(6)());
  });

  it('connectPeers syncs several documents, deletions included', () => {
    const one = createBoardDoc();
    const two = new Y.Doc();
    const three = new Y.Doc();
    addItem(one, makeItem({ id: 'one_________' }));
    connectPeers(one, two, three);
    addItem(two, makeItem({ id: 'two_________' }));
    addItem(three, makeItem({ id: 'three_______' }));
    Y.applyUpdate(three, Y.encodeStateAsUpdate(one));
    two.getMap<Y.Map<unknown>>('items').delete('one_________');
    connectPeers(one, two, three);
    expect(itemsJSON(one)).toEqual(itemsJSON(two));
    expect(itemsJSON(three)).toEqual(itemsJSON(two));
    expect(readItem(one, 'one_________')).toBeUndefined();
    expect(readItem(one, 'three_______')?.id).toBe('three_______');
  });

  it('makeItem gives distinct valid ids and accepts overrides', () => {
    const a = makeItem();
    const b = makeItem({ t: 'frame' });
    expect(a.id).not.toBe(b.id);
    expect(b.t).toBe('frame');
    expect(a.id).toHaveLength(12);
  });
});
