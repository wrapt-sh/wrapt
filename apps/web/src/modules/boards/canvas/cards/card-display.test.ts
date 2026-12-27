import type { BoardItem } from '@wrapt/board-engine';
import { describe, expect, it } from 'vitest';
import { boardItem } from '../test-support';
import { cardDisplay, cardRef, projectCardItem, projectCardItems } from './card-display';

const card = (d: Record<string, unknown> = { ref: 'T-205', title: 'Stored title' }): BoardItem =>
  boardItem({ t: 'ref_card', d });

describe('cardDisplay (BD4 T4)', () => {
  it('shows the live title of a readable entity, not the stored one', () => {
    expect(cardDisplay(card(), { state: 'ready', title: 'LiveTitle' })).toEqual({
      state: 'ready',
      available: true,
      title: 'LiveTitle',
    });
  });

  it('falls back to the key when a readable entity has no title', () => {
    expect(cardDisplay(card(), { state: 'ready', title: ' ' }).title).toBe('T-205');
  });

  it('never shows the stored title of a denied, unresolved or loading entity', () => {
    for (const state of ['unavailable', 'loading'] as const) {
      const face = cardDisplay(card(), { state, title: 'Leaked' });
      expect(face).toEqual({ state, available: false, title: '' });
    }
    expect(cardDisplay(card()).available).toBe(false);
  });

  it('reads the key of the card', () => {
    expect(cardRef(card())).toBe('T-205');
    expect(cardRef(card({}))).toBe('');
  });
});

describe('projectCardItems', () => {
  const sticky = boardItem({ t: 'sticky', text: 'hello' });

  it('draws a readable card with the live title and keeps other items as they are', () => {
    const out = projectCardItems([sticky, card()], () => ({ available: true, title: 'Live' }));
    expect(out[0]).toBe(sticky);
    expect(out[1]?.d).toEqual({ ref: 'T-205', title: 'Live' });
  });

  it('marks an unreadable card unavailable without its title or key', () => {
    const out = projectCardItems([card()], () => ({ available: false, title: '' }));
    expect(out[0]?.d).toEqual({ unavailable: true });
    expect(JSON.stringify(out[0]?.d)).not.toContain('Stored title');
    expect(JSON.stringify(out[0]?.d)).not.toContain('T-205');
  });

  it('follows revocation: readable, then denied', () => {
    let readable = true;
    const face = () =>
      readable ? { available: true, title: 'Live' } : { available: false, title: '' };
    expect(projectCardItems([card()], face)[0]?.d['title']).toBe('Live');
    readable = false;
    expect(projectCardItems([card()], face)[0]?.d['unavailable']).toBe(true);
  });

  it('returns the same list when there is no Wrapt card', () => {
    const list = [sticky];
    expect(projectCardItems(list, () => ({ available: true, title: '' }))).toBe(list);
  });
});

describe('projectCardItem', () => {
  it('is the per-item body of projectCardItems', () => {
    const sticky = boardItem({ t: 'sticky' });
    const items = [sticky, card(), card({ ref: 'T-9' })];
    const face = (item: BoardItem) =>
      item.d['ref'] === 'T-9'
        ? { available: false, title: '' }
        : { available: true, title: 'Live' };
    expect(projectCardItems(items, face)).toEqual(items.map((item) => projectCardItem(item, face)));
    expect(projectCardItem(sticky, face)).toBe(sticky);
  });
});
