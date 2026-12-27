import { ChartViewToggle, StackedBarChart, type ChartView } from '@wrapt/charts';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { cashflowQuery, summaryQuery } from '../api';
import { dayLabel, moneyAxis, moneyFull } from '../format';
import type { RevenueSearch } from '../search-params';
import type { CashflowReport, CashWindow } from '../types';
import { Footnote } from './Footnote';
import { Panel, R, Table, TD, TH } from './Panel';
import { Faint, LoadError, Loading, SwatchLegend } from './parts';
import { StatsGrid, Tile } from './SummaryTiles';

/** `+18.0%` (one decimal, like the mockup) against the previous 30 days; none when that was zero. */
function changeVsPrevious(windows: readonly CashWindow[], current: CashWindow): string | undefined {
  const prev = windows.find((w) => w.key === 'prev30')?.net_cents ?? 0;
  if (prev <= 0) return undefined;
  const pct = (current.net_cents / prev - 1) * 100;
  return `${pct < 0 ? '−' : '+'}${Math.abs(pct).toFixed(1)}% vs previous 30 days`;
}

function Windows({ report }: { report: CashflowReport }) {
  return (
    <StatsGrid>
      {report.windows.map((w) => {
        const change = w.key === 'd30' ? changeVsPrevious(report.windows, w) : undefined;
        const delta = w.key === 'today' ? `As of ${dayLabel(report.as_of)}` : change;
        return (
          <Tile
            key={w.key}
            label={w.label}
            value={moneyFull(w.net_cents, report.currency)}
            {...(delta === undefined ? {} : { delta })}
            tone={change?.startsWith('−') ? 'bad' : change ? 'good' : 'muted'}
          />
        );
      })}
    </StatsGrid>
  );
}

function DailyBars({ report }: { report: CashflowReport }) {
  const [view, setView] = useState<ChartView>('chart');
  return (
    <Panel
      title="Cash collected per day"
      actions={
        <>
          <SwatchLegend
            items={[
              { label: 'Monthly invoices', color: 'var(--s1)' },
              { label: 'Prepayments', color: 'var(--s2)' },
            ]}
          />
          <ChartViewToggle view={view} onChange={setView} />
        </>
      }
    >
      <StackedBarChart
        title="Cash collected per day"
        hideTitle
        height={260}
        view={view}
        onViewChange={setView}
        x={report.series.map((d) => d.date)}
        series={[
          {
            id: 'monthly',
            label: 'Monthly invoices',
            color: 'var(--s1)',
            values: report.series.map((d) => d.monthly_cents),
          },
          {
            id: 'prepayments',
            label: 'Prepayments',
            color: 'var(--s2)',
            values: report.series.map((d) => d.prepayments_cents),
          },
        ]}
        valueFormat={(cents) => moneyFull(cents, report.currency)}
        axisFormat={(cents) => moneyAxis(cents, report.currency)}
      />
    </Panel>
  );
}

function Prepayments({ report }: { report: CashflowReport }) {
  const refunds = report.series.reduce((sum, d) => sum + d.refunds_cents, 0);
  return (
    <Panel
      title="Prepayments in the last 30 days"
      note="Annual and quarterly plans pay up front, so cash runs ahead of MRR"
    >
      {report.prepayments.length === 0 ? (
        <p className="text-fg-3">No prepayments in this period.</p>
      ) : (
        <Table>
          <thead>
            <tr>
              <th className={TH}>Date</th>
              <th className={TH}>What</th>
              <th className={`${TH} text-right`}>Amount</th>
            </tr>
          </thead>
          <tbody>
            {report.prepayments.map((p) => (
              <tr
                key={`${p.date}-${p.customer.customer_id}-${String(p.amount_cents)}`}
                className="group/row"
              >
                <td className={`${TD} text-fg-2`}>{dayLabel(p.date)}</td>
                <td className={TD}>{`${p.customer.name}: ${p.what}`}</td>
                <td className={`${TD} ${R}`}>{moneyFull(p.amount_cents, report.currency)}</td>
              </tr>
            ))}
          </tbody>
        </Table>
      )}
      <Faint className="mt-2">
        {refunds > 0
          ? `Refunds count here, not in MRR: ${moneyFull(refunds, report.currency)} refunded in the last 30 days.`
          : 'No refunds in the last 30 days.'}
      </Faint>
    </Panel>
  );
}

/**
 * The Cash flow tab (mockup `vRevenue`, D23): the five windows as stats, the daily bars (monthly
 * invoices and prepayments, no net), the prepayments table and the refunds note. Cash is what was
 * collected, so it runs ahead of MRR for annual and quarterly plans.
 */
export function CashFlowTab({ source }: { source: string; search: RevenueSearch }) {
  const cash = useQuery(cashflowQuery(source));
  const summary = useQuery(summaryQuery(source));
  return (
    <div className="grid gap-4" data-revenue-tab="cash" data-revenue-source={source}>
      {cash.data ? (
        <>
          <Windows report={cash.data} />
          <DailyBars report={cash.data} />
          <Prepayments report={cash.data} />
        </>
      ) : (
        <Panel title="Cash flow">
          {cash.isError ? <LoadError what="The cash flow" /> : <Loading />}
        </Panel>
      )}
      <Footnote nonStripeBp={summary.data?.non_stripe_mrr_bp ?? 0} />
    </div>
  );
}
