import { ChartViewToggle, StackedBarChart, type ChartView } from '@wrapt/charts';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { meteredQuery, summaryQuery } from '../api';
import { dayLabel, moneyAxis, moneyFull } from '../format';
import type { RevenueSearch } from '../search-params';
import type { MeteredReport } from '../types';
import { Footnote } from './Footnote';
import { Panel, R, Table, TD, TH } from './Panel';
import { LoadError, Loading, SwatchLegend } from './parts';
import { StatsGrid, Tile } from './SummaryTiles';

function Stats({ report }: { report: MeteredReport }) {
  const c = report.currency;
  return (
    <StatsGrid>
      <Tile
        label="Paid"
        value={moneyFull(report.paid_cents, c)}
        delta={`${dayLabel(report.from)} – ${dayLabel(report.to)}`}
      />
      <Tile label="Open" value={moneyFull(report.open_cents, c)} delta="On open invoices" />
      <Tile
        label="Metered total"
        value={moneyFull(report.paid_cents + report.open_cents, c)}
        delta="Paid and open"
      />
    </StatsGrid>
  );
}

/** One bar per day: the plans of the day added up. */
function perDay(report: MeteredReport): { date: string; paid: number; open: number }[] {
  const days = new Map<string, { date: string; paid: number; open: number }>();
  for (const row of report.items) {
    const day = days.get(row.date) ?? { date: row.date, paid: 0, open: 0 };
    day.paid += row.paid_cents;
    day.open += row.open_cents;
    days.set(row.date, day);
  }
  return [...days.values()].sort((a, b) => a.date.localeCompare(b.date));
}

function DailyBars({ report }: { report: MeteredReport }) {
  const [view, setView] = useState<ChartView>('chart');
  const days = perDay(report);
  return (
    <Panel
      title="Metered revenue per day"
      actions={
        <>
          <SwatchLegend
            items={[
              { label: 'Paid', color: 'var(--s1)' },
              { label: 'Open', color: 'var(--s2)' },
            ]}
          />
          <ChartViewToggle view={view} onChange={setView} />
        </>
      }
    >
      <StackedBarChart
        title="Metered revenue per day"
        hideTitle
        height={260}
        view={view}
        onViewChange={setView}
        x={days.map((d) => d.date)}
        series={[
          { id: 'paid', label: 'Paid', color: 'var(--s1)', values: days.map((d) => d.paid) },
          { id: 'open', label: 'Open', color: 'var(--s2)', values: days.map((d) => d.open) },
        ]}
        valueFormat={(cents) => moneyFull(cents, report.currency)}
        axisFormat={(cents) => moneyAxis(cents, report.currency)}
      />
    </Panel>
  );
}

function ByPlan({ report }: { report: MeteredReport }) {
  const plans = new Map<
    string,
    { key: string; name: string; lines: number; paid: number; open: number }
  >();
  for (const row of report.items) {
    const plan = plans.get(row.plan_key) ?? {
      key: row.plan_key,
      name: row.product_name,
      lines: 0,
      paid: 0,
      open: 0,
    };
    plan.lines += row.lines;
    plan.paid += row.paid_cents;
    plan.open += row.open_cents;
    plans.set(row.plan_key, plan);
  }
  const rows = [...plans.values()].sort((a, b) => b.paid + b.open - (a.paid + a.open));
  return (
    <Panel title="Metered revenue by plan">
      <Table>
        <thead>
          <tr>
            <th className={TH}>Plan</th>
            <th className={`${TH} text-right`}>Invoice lines</th>
            <th className={`${TH} text-right`}>Paid</th>
            <th className={`${TH} text-right`}>Open</th>
          </tr>
        </thead>
        <tbody>
          {rows.map((p) => (
            <tr key={p.key} className="group/row">
              <td className={TD}>{p.name}</td>
              <td className={`${TD} ${R}`}>{String(p.lines)}</td>
              <td className={`${TD} ${R}`}>{moneyFull(p.paid, report.currency)}</td>
              <td className={`${TD} ${R}`}>{moneyFull(p.open, report.currency)}</td>
            </tr>
          ))}
        </tbody>
      </Table>
    </Panel>
  );
}

/**
 * The Metered tab (PRD-09 REV-FR-18; no mockup tab, so the mockup's stats, chart and table):
 * metered revenue per day (paid against open) and per plan.
 */
export function MeteredTab({ source }: { source: string; search: RevenueSearch }) {
  const metered = useQuery(meteredQuery(source));
  const summary = useQuery(summaryQuery(source));
  const report = metered.data;
  return (
    <div className="grid gap-4" data-revenue-tab="metered" data-revenue-source={source}>
      {report ? (
        <>
          <Stats report={report} />
          {report.items.length === 0 ? (
            <Panel title="Metered revenue by plan">
              <p className="text-fg-3">No metered revenue in this period.</p>
            </Panel>
          ) : (
            <>
              <DailyBars report={report} />
              <ByPlan report={report} />
            </>
          )}
        </>
      ) : (
        <Panel title="Metered revenue">
          {metered.isError ? <LoadError what="Metered revenue" /> : <Loading />}
        </Panel>
      )}
      <Footnote nonStripeBp={summary.data?.non_stripe_mrr_bp ?? 0} />
    </div>
  );
}
