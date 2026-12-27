import { describe, expect, it } from 'vitest';
import { searchItems } from './search.ts';
import type { CardFaceResolver } from './search.ts';
import type { BoardItem } from './types.ts';

function item(id: string, overrides: Partial<BoardItem> = {}): BoardItem {
  return {
    id,
    t: 'sticky',
    g: [0, 0, 100, 100, 0, null],
    z: 'a0',
    lock: false,
    s: {},
    d: {},
    c: null,
    by: 'user:00000000-0000-7000-8000-000000000001',
    ts: 0,
    up: 0,
    pr: null,
    text: '',
    ...overrides,
  };
}

describe('searchItems', () => {
  it('returns nothing for an empty or blank query', () => {
    const items = [item('a', { text: 'Hello' })];
    expect(searchItems(items, '')).toEqual([]);
    expect(searchItems(items, '   ')).toEqual([]);
  });

  it('matches case-insensitively in the plain text of rich text', () => {
    const items = [item('a', { text: 'Ship the Onboarding flow' }), item('b', { text: 'Other' })];
    expect(searchItems(items, 'ONBOARDING').map((hit) => hit.id)).toEqual(['a']);
  });

  it('matches a card title, a ref and a connector label', () => {
    const items = [
      item('c', { t: 'card', d: { title: 'Pricing page' } }),
      item('d', { t: 'shape', d: { ref: 'N-12' } }),
      item('e', { t: 'connector', c: { lb: 'depends on' } }),
    ];
    expect(searchItems(items, 'pricing').map((hit) => hit.id)).toEqual(['c']);
    expect(searchItems(items, 'n-12').map((hit) => hit.id)).toEqual(['d']);
    expect(searchItems(items, 'depends').map((hit) => hit.id)).toEqual(['e']);
  });

  it('reports one hit per item with a snippet around the match, in the given order', () => {
    const long = 'x'.repeat(60) + ' needle ' + 'y'.repeat(60);
    const items = [item('b', { text: long }), item('a', { text: 'a needle b needle' })];
    const hits = searchItems(items, 'needle');
    expect(hits.map((hit) => hit.id)).toEqual(['b', 'a']);
    expect(hits[0]?.snippet).toContain('needle');
    expect(hits[0]?.snippet.startsWith('…')).toBe(true);
    expect(hits[0]?.snippet.endsWith('…')).toBe(true);
    expect(hits[1]?.snippet).toBe('a needle b needle');
  });

  it('matches a ref_card only through the card face resolver', () => {
    const card = item('r', { t: 'ref_card', d: { ref: 'T-205', title: 'Raw title' } });
    expect(searchItems([card], 'T-205')).toEqual([]);
    expect(searchItems([card], 'raw')).toEqual([]);
    const live: CardFaceResolver = () => ({ available: true, title: 'Fix login' });
    expect(searchItems([card], 'login', live).map((hit) => hit.id)).toEqual(['r']);
    expect(searchItems([card], 't-205', live).map((hit) => hit.id)).toEqual(['r']);
    expect(searchItems([card], 'raw', live)).toEqual([]);
  });

  it('never matches a denied or unresolved ref_card, neither by title nor by key', () => {
    const card = item('r', { t: 'ref_card', d: { ref: 'T-205', title: 'Secret plan' } });
    const denied: CardFaceResolver = () => ({ available: false, title: '' });
    expect(searchItems([card], 'secret', denied)).toEqual([]);
    expect(searchItems([card], 'T-205', denied)).toEqual([]);
    expect(searchItems([card], 'unavailable', denied)).toEqual([]);
  });

  it('finds file names, embed urls and titles, table cells and tags', () => {
    const items = [
      item('file', { t: 'file', d: { name: 'brief.pdf', size: 10 } }),
      item('embed', { t: 'embed', d: { url: 'https://docs.example/launch' } }),
      item('titled', { t: 'embed', d: { url: 'https://x.example', title: 'Roadmap tour' } }),
      item('table', {
        t: 'table',
        d: {
          cells: [
            ['Plan', 'Price'],
            ['Team', 'twelve'],
          ],
        },
      }),
      item('tagged', { d: { tags: ['Q4 launch', 'ops'] } }),
      item('plain', { text: 'nothing here' }),
    ];
    expect(searchItems(items, 'brief').map((hit) => hit.id)).toEqual(['file']);
    expect(searchItems(items, 'docs.example').map((hit) => hit.id)).toEqual(['embed']);
    expect(searchItems(items, 'roadmap').map((hit) => hit.id)).toEqual(['titled']);
    expect(searchItems(items, 'twelve').map((hit) => hit.id)).toEqual(['table']);
    expect(searchItems(items, 'twelve')[0]?.snippet).toBe('twelve');
    expect(searchItems(items, 'q4').map((hit) => hit.id)).toEqual(['tagged']);
    expect(searchItems(items, 'launch').map((hit) => hit.id)).toEqual(['embed', 'tagged']);
  });

  it('reads a table without usable cells as empty', () => {
    const broken = item('t', { t: 'table', d: { cells: 'oops' } });
    expect(searchItems([broken], 'oops')).toEqual([]);
  });
});
