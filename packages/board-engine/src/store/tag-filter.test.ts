import { describe, expect, it } from 'vitest';
import {
  collectTags,
  dimmedByTagFilter,
  formatTagParam,
  itemTags,
  matchesTagFilter,
  parseTagParam,
  toggleTag,
} from './tag-filter.ts';

function entry(id: string, tags?: unknown): { id: string; d: Record<string, unknown> } {
  return { id, d: tags === undefined ? {} : { tags } };
}

const items = [
  entry('a', ['launch', 'Pricing']),
  entry('b', ['pricing']),
  entry('c', ['ops']),
  entry('d'),
  entry('e', 'not a list'),
];

describe('tag filter model', () => {
  it('reads the normalised tags of an item', () => {
    expect(itemTags(entry('x', ['  a ', 'A', 'b']))).toEqual(['a', 'b']);
    expect(itemTags(entry('x', 'a'))).toEqual([]);
    expect(itemTags(entry('x'))).toEqual([]);
  });

  it('matches everything without a selection', () => {
    for (const item of items) expect(matchesTagFilter(item, [])).toBe(true);
    expect(dimmedByTagFilter(items, []).size).toBe(0);
  });

  it('matches an item with any of the selected tags, ignoring case', () => {
    expect(matchesTagFilter(items[0] ?? entry('x'), ['PRICING'])).toBe(true);
    expect(matchesTagFilter(items[1] ?? entry('x'), ['launch', 'pricing'])).toBe(true);
    expect(matchesTagFilter(items[2] ?? entry('x'), ['launch', 'pricing'])).toBe(false);
    expect(matchesTagFilter(items[3] ?? entry('x'), ['launch'])).toBe(false);
  });

  it('lists the items that do not match, to dim them', () => {
    expect([...dimmedByTagFilter(items, ['pricing'])].sort()).toEqual(['c', 'd', 'e']);
    expect([...dimmedByTagFilter(items, ['launch', 'ops'])].sort()).toEqual(['b', 'd', 'e']);
  });

  it('counts tags, most used first, merging case variants', () => {
    expect(collectTags(items)).toEqual([
      { tag: 'Pricing', count: 2 },
      { tag: 'launch', count: 1 },
      { tag: 'ops', count: 1 },
    ]);
  });

  it('toggles a tag in the selection', () => {
    expect(toggleTag([], 'ops')).toEqual(['ops']);
    expect(toggleTag(['ops'], 'OPS')).toEqual([]);
    expect(toggleTag(['ops'], ' launch ')).toEqual(['ops', 'launch']);
    expect(toggleTag(['ops'], '   ')).toEqual(['ops']);
  });

  it('round trips the ?tag= param', () => {
    expect(parseTagParam(undefined)).toEqual([]);
    expect(parseTagParam('')).toEqual([]);
    expect(parseTagParam('a, b,a,,c')).toEqual(['a', 'b', 'c']);
    expect(formatTagParam([])).toBeUndefined();
    expect(formatTagParam(['a', 'B', 'a'])).toBe('a,B');
    expect(parseTagParam(formatTagParam(['x', 'y']))).toEqual(['x', 'y']);
  });
});
