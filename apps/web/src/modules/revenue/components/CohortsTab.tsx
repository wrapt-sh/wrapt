import { SegmentedControl } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { cohortsQuery, summaryQuery } from '../api';
import { dayLabel, moneyFull, monthShort } from '../format';
import { useSearchPatch } from '../hooks/useRevenueSearch';
import type { RevenueSearch } from '../search-params';
import type { CohortMode, CohortPeriod, CohortRow, CohortMatrix } from '../types';
import { Footnote } from './Footnote';
import { Panel } from './Panel';
import { Faint, LoadError, Loading } from './parts';

const TITLE = 'Retention by first-payment cohort';

const MODES = [
  { value: 'revenue', label: 'Revenue retention' },
  { value: 'logo', label: 'Customer retention' },
] as const;

const NOTE: Record<CohortMode, string> = {
  revenue:
    'Share of each cohort’s starting MRR still billed in month N. Above 100% means expansion outgrew churn and contraction.',
  logo: 'Share of each cohort’s customers still paying in month N.',
};

const UNIT: Record<CohortPeriod, string> = {
  week: 'Week',
  month: 'Month',
  quarter: 'Quarter',
  year: 'Year',
};

/** The cohort's row label: `Jun`, `Sep 28` (week), `Q3 2026`, `2026`. */
function cohortLabel(iso: string, period: CohortPeriod): string {
  switch (period) {
    case 'month':
      return monthShort(iso);
    case 'week':
      return dayLabel(iso);
    case 'quarter':
      return `Q${String(Math.floor((Number(iso.slice(5, 7)) - 1) / 3) + 1)} ${iso.slice(0, 4)}`;
    case 'year':
      return iso.slice(0, 4);
  }
}

/** The mockup's shading: 8 % to 90 % of `--s1` by `(value - 88) * 3.2`; light text from 106 %. */
export const heat = (percent: number): number =>
  Math.round(Math.max(8, Math.min(90, (percent - 88) * 3.2)));

const CELL = 'grid h-[26px] place-items-center rounded-[3px] tabular-nums';
const HEAD = 'text-center text-fg-3';

function HeatGrid({ matrix, mode }: { matrix: CohortMatrix; mode: CohortMode }) {
  const periods = Math.max(...matrix.cohorts.map((c) => c.cells.length));
  const unit = UNIT[matrix.period];
  const what = mode === 'revenue' ? 'MRR' : 'customers';
  const firstColumn = '52px 72px';
  return (
    <div
      role="table"
      aria-label={TITLE}
      className="grid gap-0.5 overflow-x-auto text-[11px]"
      style={{
        gridTemplateColumns: `${firstColumn} repeat(${String(periods)}, minmax(44px, 1fr))`,
      }}
    >
      <div role="row" className="contents">
        <span role="columnheader" />
        <span role="columnheader" className={HEAD}>
          New MRR
        </span>
        {Array.from({ length: periods }, (_, i) => (
          <span key={i} role="columnheader" className={HEAD}>
            {`${unit} ${String(i)}`}
          </span>
        ))}
      </div>
      {matrix.cohorts.map((row) => (
        <HeatRow
          key={row.cohort}
          row={row}
          matrix={matrix}
          periods={periods}
          what={what}
          mode={mode}
        />
      ))}
    </div>
  );
}

function HeatRow({
  row,
  matrix,
  periods,
  what,
  mode,
}: {
  row: CohortRow;
  matrix: CohortMatrix;
  periods: number;
  what: string;
  mode: CohortMode;
}) {
  const label = cohortLabel(row.cohort, matrix.period);
  return (
    <div role="row" className="contents">
      <span role="rowheader" className="flex items-center pr-1.5 whitespace-nowrap text-fg-3">
        {label}
      </span>
      <span
        role="cell"
        className={HEAD}
        title={`${String(row.size)} ${row.size === 1 ? 'customer' : 'customers'}`}
      >
        {moneyFull(row.initial_mrr_cents, matrix.currency)}
      </span>
      {Array.from({ length: periods }, (_, i) => {
        const cell = row.cells.find((c) => c.offset === i);
        if (!cell) return <span key={i} aria-hidden="true" />;
        const percent = Math.round(
          (mode === 'revenue' ? cell.revenue_retention_bp : cell.logo_retention_bp) / 100,
        );
        const shade = heat(percent);
        const light = percent >= 106;
        return (
          <span
            key={i}
            role="cell"
            className={CELL}
            data-heat={shade}
            data-ink={light ? 'light' : undefined}
            title={`${label} cohort, ${UNIT[matrix.period].toLowerCase()} ${String(i)}: ${String(percent)}% of starting ${what}`}
            style={{
              background: `color-mix(in oklab, var(--s1) ${String(shade)}%, var(--surface))`, // color-check-ignore: mixes tokens only (ADR-0023)
              color: light ? 'var(--on-glyph)' : 'var(--fg)',
            }}
          >
            {`${String(percent)}%`}
          </span>
        );
      })}
    </div>
  );
}

/**
 * The Cohorts tab (mockup `vRevenue`, D22): the heat grid of retention by first-payment cohort and
 * the Revenue / Customer retention switch. Every cell carries both ratios, so the switch is local;
 * its choice lives in the URL (`cohort`).
 */
export function CohortsTab({ source, search }: { source: string; search: RevenueSearch }) {
  const patch = useSearchPatch<RevenueSearch>();
  const query = useQuery(cohortsQuery(source));
  const summary = useQuery(summaryQuery(source));
  const mode: CohortMode = search.cohort ?? 'revenue';
  const matrix = query.data;
  return (
    <div className="grid gap-4" data-revenue-tab="cohorts" data-revenue-source={source}>
      <Panel
        title={TITLE}
        actions={
          <SegmentedControl
            label="Retention"
            value={mode}
            options={MODES}
            onValueChange={(value) => {
              patch({ cohort: value === 'revenue' ? undefined : value });
            }}
          />
        }
      >
        {matrix ? (
          matrix.cohorts.length === 0 ? (
            <p className="text-fg-3">No cohorts yet.</p>
          ) : (
            <>
              <HeatGrid matrix={matrix} mode={mode} />
              <Faint className="mt-2.5 text-[12.5px]">{NOTE[mode]}</Faint>
            </>
          )
        ) : query.isError ? (
          <LoadError what="The cohorts" />
        ) : (
          <Loading />
        )}
      </Panel>
      <Footnote nonStripeBp={summary.data?.non_stripe_mrr_bp ?? 0} />
    </div>
  );
}
