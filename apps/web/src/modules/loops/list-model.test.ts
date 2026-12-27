import { describe, expect, it } from 'vitest';
import { firstLoopKey, groupLoops, loopsSubtitle } from './list-model';
import type { LoopListItem } from './types';

const item = (n: number, patch: Partial<LoopListItem> = {}): LoopListItem =>
  ({
    key: `L-${String(n)}`,
    ref: `L-${String(n)}`,
    number: n,
    name: `Loop ${String(n)}`,
    status: 'active',
    pending_reviews: 0,
    runs_7d: 0,
    trigger_summary: 'Manual',
    ...patch,
  }) as LoopListItem;

describe('groupLoops (D6)', () => {
  it('orders the groups Waiting for review, Active, Paused, Drafts and keeps the API order inside', () => {
    const groups = groupLoops([
      item(1, { status: 'draft' }),
      item(2, { status: 'paused' }),
      item(3),
      item(4, { pending_reviews: 2 }),
      item(5, { status: 'paused', pending_reviews: 1 }),
      item(6),
    ]);
    expect(groups.map((g) => [g.label, g.items.map((i) => i.key)])).toEqual([
      ['Waiting for review', ['L-4', 'L-5']],
      ['Active', ['L-3', 'L-6']],
      ['Paused', ['L-2']],
      ['Drafts', ['L-1']],
    ]);
  });

  it('leaves out archived loops and empty groups', () => {
    const groups = groupLoops([item(1, { status: 'archived' }), item(2)]);
    expect(groups.map((g) => g.label)).toEqual(['Active']);
    expect(groupLoops([])).toEqual([]);
  });

  it('the first loop is the first of the first group', () => {
    expect(firstLoopKey(groupLoops([item(1), item(2, { pending_reviews: 1 })]))).toBe('L-2');
    expect(firstLoopKey([])).toBeUndefined();
  });
});

describe('loopsSubtitle (D13)', () => {
  it('counts only the results waiting for review', () => {
    expect(
      loopsSubtitle([
        item(1, { runs_7d: 20, pending_reviews: 3 }),
        item(2, { runs_7d: 6, pending_reviews: 2 }),
        item(3, { status: 'paused', runs_7d: 1 }),
        item(4, { status: 'draft' }),
      ]),
    ).toBe('5 results waiting for review');
  });

  it('uses the singular and says nothing when no result waits', () => {
    expect(loopsSubtitle([item(1, { runs_7d: 1, pending_reviews: 1 })])).toBe(
      '1 result waiting for review',
    );
    expect(loopsSubtitle([item(1, { runs_7d: 4 })])).toBe('');
    expect(loopsSubtitle([])).toBe('');
  });
});
