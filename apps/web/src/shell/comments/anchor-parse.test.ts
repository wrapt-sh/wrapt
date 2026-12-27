import { describe, expect, it } from 'vitest';
import { parseCommentAnchor } from './api';

describe('parseCommentAnchor', () => {
  it('accepts an item anchor and a point', () => {
    expect(parseCommentAnchor({ item: 'abc_123-X' })).toEqual({ item: 'abc_123-X' });
    expect(parseCommentAnchor({ x: 1.5, y: -20 })).toEqual({ x: 1.5, y: -20 });
  });

  it('keeps only the item of an item anchor', () => {
    expect(parseCommentAnchor({ item: 'a1', x: 1, y: 2, extra: true })).toEqual({ item: 'a1' });
  });

  it('keeps only x and y of a point', () => {
    expect(parseCommentAnchor({ x: 1, y: 2, extra: true })).toEqual({ x: 1, y: 2 });
  });

  it('rejects anything else', () => {
    for (const junk of [
      '',
      '#',
      '#item1',
      'item1',
      { item: '' },
      { item: '#a' },
      { item: 'bad id' },
      { item: 'a'.repeat(33) },
      { item: 7 },
      { item: null },
      { x: 1 },
      { x: '1', y: '2' },
      { x: Number.NaN, y: 0 },
      { x: 0, y: Number.POSITIVE_INFINITY },
      [1, 2],
      42,
      true,
      undefined,
    ]) {
      expect(parseCommentAnchor(junk)).toBeNull();
    }
  });

  it('turns null into null', () => {
    expect(parseCommentAnchor(null)).toBeNull();
  });
});
