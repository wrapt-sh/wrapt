import { describe, expect, it } from 'vitest';
import type { BoardColumn, DealCard } from '../types';
import { layoutColumns } from './board-model';

/** A card with the fields the model reads; the rest of the generated type is not needed here. */
const card = (deal: string, patch: Partial<DealCard> = {}): DealCard => {
  const base: Partial<DealCard> = {
    deal,
    company: `C-${deal}`,
    company_name: `Company ${deal}`,
    stage: 'inbound',
    status: 'open',
    rank: 'a0',
    value_cents: 100_000,
    value_one_time_cents: null,
    weighted_value_cents: null,
    closed_at: null,
  };
  return { ...base, ...patch } as DealCard;
};

const column = (key: string, kind: BoardColumn['kind'], cards: DealCard[], patch = {}) =>
  ({
    key,
    name: key,
    kind,
    count: cards.length,
    value_cents: cards.reduce((s, c) => s + (c.value_cents ?? 0), 0),
    without_value: cards.filter((c) => c.value_cents == null && c.value_one_time_cents == null)
      .length,
    cards,
    next_cursor: null,
    ...patch,
  }) as BoardColumn;

describe('layoutColumns, the optimistic move (CP3a)', () => {
  it('moves the value and the without-a-value count', () => {
    const priced = card('D-1');
    const unpriced = card('D-2', { value_cents: null, rank: 'a1' });
    const stages = [
      column('inbound', 'open', [priced, unpriced]),
      column('demo', 'open', [], { without_value: 0 }),
    ];
    const view = layoutColumns(stages, {}, { 'D-2': { stage: 'demo', status: 'open' } });
    const inbound = view.find((c) => c.key === 'inbound');
    const demo = view.find((c) => c.key === 'demo');
    expect(inbound).toMatchObject({ count: 1, value_cents: 100_000, without_value: 0 });
    expect(demo).toMatchObject({ count: 1, value_cents: 0, without_value: 1 });
  });
});
