import { cn } from '@wrapt/ui';
import type { ReactNode } from 'react';
import {
  moneyFull,
  moneyCompact,
  moneyPrecise,
  moneySigned,
  monthLong,
  pctBp,
  previousMonthLong,
  signedPctBp,
} from '../format';
import type { RevenueSummary } from '../types';

export type Tone = 'good' | 'bad' | 'muted';

const TONE: Record<Tone, string> = {
  good: 'text-good-ink',
  bad: 'text-bad-ink',
  muted: 'text-fg-2',
};

/** The mockup's `.stat`: label, value and delta in a column, a line between tiles. */
export function Tile({
  label,
  value,
  definition,
  delta,
  tone = 'muted',
}: {
  label: string;
  value: ReactNode;
  definition?: string | undefined;
  delta?: string | undefined;
  tone?: Tone;
}) {
  return (
    <div
      role="group"
      aria-label={label}
      title={definition}
      className="flex min-w-0 flex-col gap-0.5 border-l border-line px-4 pt-[13px] pb-3 first:border-l-0 max-[760px]:border-t max-[760px]:border-l-0 max-[760px]:first:border-t-0"
    >
      <span className="text-xs text-fg-2">{label}</span>
      <span className="text-[22px] leading-[1.25] font-semibold tracking-[-0.02em]">{value}</span>
      {delta === undefined ? null : (
        <span data-tone={tone} className={cn('text-xs', TONE[tone])}>
          {delta}
        </span>
      )}
    </div>
  );
}

/** The mockup's `.stats`: one bordered surface, tiles side by side with a line between. */
export function StatsGrid({ children }: { children: ReactNode }) {
  return (
    <div className="grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] rounded-lg border border-line bg-surface shadow-sm">
      {children}
    </div>
  );
}

const plural = (n: number, one: string, many: string): string =>
  `${String(n)} ${n === 1 ? one : many}`;

/**
 * The six tiles of the Overview (mockup `vRevenue`): wording and order as the mockup, values from
 * `GET /revenue/summary`. A ratio the server could not compute (no MRR at the start of the
 * period) prints a dash; each tile carries the server's definition as its tooltip.
 */
export function SummaryTiles({ summary }: { summary: RevenueSummary }) {
  const t = summary.tiles;
  const c = summary.currency;
  const defs = new Map(summary.definitions.map((d) => [d.key, d.text]));
  const change = t.mrr_change_bp;
  const arr = moneyCompact(t.arr_cents, c);
  const mrrDelta =
    change == null
      ? `No MRR in ${previousMonthLong(summary.from)} · ARR ${arr}`
      : `${signedPctBp(change)} vs ${previousMonthLong(summary.from)} · ARR ${arr}`;
  const perSeat =
    t.arpa_per_seat_cents == null
      ? null
      : `${moneyPrecise(t.arpa_per_seat_cents, c)} per seat after annual discounts`;
  const nrr = t.net_mrr_retention_bp;
  return (
    <StatsGrid>
      <Tile
        label="MRR"
        value={moneyFull(t.mrr_cents, c)}
        definition={defs.get('mrr')}
        delta={mrrDelta}
        tone={change == null ? 'muted' : change < 0 ? 'bad' : 'good'}
      />
      <Tile
        label={`Net new MRR, ${monthLong(summary.to)}`}
        value={moneySigned(t.net_new_mrr_cents, c)}
        definition={defs.get('net_new_mrr')}
        delta={`${moneySigned(t.mrr_in_cents, c)} in, ${moneySigned(-t.mrr_out_cents, c)} out`}
      />
      <Tile
        label="Active customers"
        value={String(t.active_customers)}
        definition={defs.get('active_customers')}
        delta={`${plural(t.active_subscriptions, 'subscription', 'subscriptions')} · ${plural(t.seats, 'seat', 'seats')}`}
      />
      <Tile
        label="Gross revenue churn"
        value={t.gross_mrr_churn_bp == null ? '–' : pctBp(t.gross_mrr_churn_bp)}
        definition={defs.get('gross_mrr_churn')}
        delta={`${plural(t.churned_customers, 'customer', 'customers')} churned this month`}
      />
      <Tile
        label="Net MRR retention"
        value={nrr == null ? '–' : pctBp(nrr)}
        definition={defs.get('net_mrr_retention')}
        delta={
          nrr != null && nrr < 10000
            ? 'Churn and contraction outweigh expansion'
            : 'Expansion covers churn and contraction'
        }
      />
      <Tile
        label="ARPA"
        value={t.arpa_cents == null ? '–' : moneyFull(t.arpa_cents, c)}
        definition={defs.get('arpa')}
        delta={perSeat ?? 'No seats yet'}
      />
    </StatsGrid>
  );
}
