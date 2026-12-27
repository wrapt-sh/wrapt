import { generateKeyBetween } from 'fractional-indexing';
import type { PipelineTotals } from '../format';
import type { BoardColumn, DealCard } from '../types';

/*
 * The board's optimistic view (CC4b S2). The server owns the order; until a write settles, a card
 * that was dropped sits where it was dropped (`pending`), and the column counts and totals follow.
 * Open columns order by rank, Won and Lost by `closed_at`, newest first (CRM-FR-02).
 */

/** What a drop did to a card, applied over the fetched card until the write settles. */
export interface Pending {
  stage: string;
  status: DealCard['status'];
  rank?: string;
  closed_at?: string | null;
  lost_reason?: string | null;
}

export interface ColumnView extends Omit<BoardColumn, 'cards'> {
  cards: DealCard[];
}

/** A rank between two neighbours; `undefined` when they are out of order (the server decides). */
export function rankBetween(after?: string, before?: string): string | undefined {
  try {
    return generateKeyBetween(after ?? null, before ?? null);
  } catch {
    return undefined;
  }
}

const byRank = (a: DealCard, b: DealCard) => (a.rank < b.rank ? -1 : a.rank > b.rank ? 1 : 0);
const byClosed = (a: DealCard, b: DealCard) => (b.closed_at ?? '').localeCompare(a.closed_at ?? '');

/** Columns in pipeline order with the loaded pages appended and the pending drops applied. */
export function layoutColumns(
  stages: readonly BoardColumn[],
  more: Readonly<Record<string, readonly DealCard[]>>,
  pending: Readonly<Record<string, Pending>>,
  /** The stages' win probabilities (`pricing.stage_probabilities`): the weighted total follows a drop. */
  probabilities?: Readonly<Record<string, number>>,
): ColumnView[] {
  // A card the fresh first pages name wins over an appended page that is not read again yet.
  const fresh = new Set(stages.flatMap((column) => column.cards.map((card) => card.deal)));
  const loaded = stages.map((column) => {
    const seen = new Set<string>();
    const appended = (more[column.key] ?? []).filter((card) => !fresh.has(card.deal));
    const cards = [...column.cards, ...appended].filter((card) => {
      if (seen.has(card.deal)) return false;
      seen.add(card.deal);
      return true;
    });
    return { column, cards };
  });
  const moved = (card: DealCard): DealCard => {
    const change = pending[card.deal];
    if (!change) return card;
    return {
      ...card,
      stage: change.stage,
      status: change.status,
      rank: change.rank ?? card.rank,
      ...(change.closed_at === undefined ? {} : { closed_at: change.closed_at }),
      ...(change.lost_reason === undefined ? {} : { lost_reason: change.lost_reason }),
      ...(change.status === 'lost'
        ? { value_cents: null, value_one_time_cents: null, weighted_value_cents: null }
        : {}),
    };
  };
  const all = loaded.flatMap(({ cards }) => cards.map(moved));
  return loaded.map(({ column, cards: original }) => {
    const here = all.filter((card) => card.stage === column.key);
    const cards = here.sort(column.kind === 'open' ? byRank : byClosed);
    const stayed = new Set(original.map((c) => c.deal));
    const leaving = original.filter(
      (c) => pending[c.deal] && pending[c.deal]?.stage !== column.key,
    );
    const arriving = cards.filter((c) => !stayed.has(c.deal));
    const sum = (list: readonly DealCard[], of: (card: DealCard) => number | null | undefined) =>
      list.reduce((s, c) => s + (of(c) ?? 0), 0);
    const value = (list: readonly DealCard[]) => sum(list, (c) => c.value_cents);
    const oneTime = (list: readonly DealCard[]) => sum(list, (c) => c.value_one_time_cents);
    const unvalued = (list: readonly DealCard[]) =>
      list.filter((c) => c.value_cents == null && c.value_one_time_cents == null).length;
    // What a card adds to this column's weighted total: its value at the stage's win probability
    // (half up), a won card in full, a lost one nothing. Only known when the probabilities are.
    const weight = (card: DealCard): number => {
      if (column.kind === 'won') return card.value_cents ?? 0;
      if (column.kind === 'lost') return 0;
      return Math.round(((card.value_cents ?? 0) * (probabilities?.[column.key] ?? 0)) / 100);
    };
    const total = Math.max(
      0,
      (column.total_cents ?? column.value_cents) - value(leaving) + value(arriving),
    );
    return {
      ...column,
      cards,
      count: column.count - leaving.length + arriving.length,
      value_cents: column.kind === 'lost' ? 0 : total,
      ...(column.total_cents === undefined
        ? {}
        : { total_cents: column.kind === 'lost' ? 0 : total }),
      ...(column.one_time_cents === undefined
        ? {}
        : {
            one_time_cents:
              column.kind === 'lost'
                ? 0
                : Math.max(0, column.one_time_cents - oneTime(leaving) + oneTime(arriving)),
          }),
      ...(column.weighted_cents === undefined || probabilities === undefined
        ? {}
        : {
            weighted_cents: Math.max(
              0,
              column.weighted_cents -
                sum(leaving, (c) => c.weighted_value_cents) +
                sum(arriving, weight),
            ),
          }),
      ...(column.without_value === undefined
        ? {}
        : {
            without_value: Math.max(
              0,
              column.without_value - unvalued(leaving) + unvalued(arriving),
            ),
          }),
    };
  });
}

/**
 * The totals of the open deals, summed over the board's open columns (mockup `crmTotals`: won and
 * lost never weigh, one-time amounts are their own figure). A column without the CP1 fields counts
 * its `value_cents` and no weighted or one-time amount.
 */
export function boardTotals(columns: readonly BoardColumn[]): PipelineTotals {
  const open = columns.filter((column) => column.kind === 'open');
  const add = (of: (column: BoardColumn) => number) => open.reduce((s, c) => s + of(c), 0);
  return {
    open: add((c) => c.count),
    totalCents: add((c) => c.total_cents ?? c.value_cents),
    weightedCents: add((c) => c.weighted_cents ?? 0),
    oneTimeCents: add((c) => c.one_time_cents ?? 0),
  };
}
