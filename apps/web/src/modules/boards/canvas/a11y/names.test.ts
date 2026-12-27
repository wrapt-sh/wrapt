import { describe, expect, it } from 'vitest';
import { boardItem, itemId } from '../test-support';
import { itemName, kindName, listEntries, selectionMessage, withArticle } from './names';

describe('item names (BD7c1 C3)', () => {
  it('names each kind and its text', () => {
    expect(itemName(boardItem({ t: 'sticky', text: 'Releases were calm' }))).toBe(
      'Sticky note: Releases were calm',
    );
    expect(itemName(boardItem({ t: 'text', text: 'Hello' }))).toBe('Text: Hello');
    expect(itemName(boardItem({ t: 'shape', text: 'Why' }))).toBe('Shape: Why');
    expect(itemName(boardItem({ t: 'frame', d: { title: 'Retro' } }))).toBe('Frame: Retro');
    expect(itemName(boardItem({ t: 'frame' }))).toBe('Frame: Frame');
    expect(itemName(boardItem({ t: 'ref_card', d: { ref: 'T-12' } }))).toBe('Wrapt card: T-12');
    expect(itemName(boardItem({ t: 'image' }))).toBe('Image: Untitled');
    expect(itemName(boardItem({ t: 'table' }))).toBe('Table: Untitled');
    expect(kindName({ t: 'stroke' })).toBe('Pen');
  });

  it('puts an article before a kind', () => {
    expect(withArticle('Sticky note')).toBe('A sticky note');
    expect(withArticle('Image')).toBe('An image');
    expect(withArticle('Embed')).toBe('An embed');
  });

  it('lists the items in z order with the frame and the position', () => {
    const entries = listEntries([
      boardItem({ id: itemId(1), t: 'frame', z: 'a0', d: { title: 'Retro' } }),
      boardItem({
        id: itemId(2),
        t: 'sticky',
        z: 'a1',
        text: 'Calm',
        g: [10, 10, 100, 100, 0, itemId(1)],
      }),
      boardItem({ id: itemId(3), t: 'sticky', z: 'a2', text: 'Loose' }),
    ]);
    expect(entries.map((e) => e.id)).toEqual([itemId(1), itemId(2), itemId(3)]);
    expect(entries[1]).toMatchObject({
      name: 'Sticky note: Calm',
      frame: 'Retro',
      index: 2,
      total: 3,
      label: 'Sticky note: Calm, in frame Retro, 2 of 3',
    });
    expect(entries[2]?.label).toBe('Sticky note: Loose, 3 of 3');
    expect(entries[2]?.frame).toBeNull();
  });

  it('never shows an id', () => {
    const entries = listEntries([boardItem({ id: itemId(9), t: 'sticky', text: '' })]);
    expect(entries[0]?.label).not.toContain(itemId(9));
  });

  it('says what a selection is', () => {
    const entries = listEntries([
      boardItem({ id: itemId(1), t: 'sticky', text: 'Calm', z: 'a0' }),
      boardItem({ id: itemId(2), t: 'sticky', text: 'Loose', z: 'a1' }),
    ]);
    expect(selectionMessage([], entries)).toBe('Selection cleared');
    expect(selectionMessage([itemId(1)], entries)).toBe('Selected Sticky note: Calm');
    expect(selectionMessage([itemId(1), itemId(2)], entries)).toBe('2 items selected');
  });
});
