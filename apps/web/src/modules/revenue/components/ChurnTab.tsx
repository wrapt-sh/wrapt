import { cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { churnQuery, summaryQuery } from '../api';
import { dayLabel, moneyFull, moneySigned, monthFull, pctBp, signedPctBp } from '../format';
import type { RevenueSearch } from '../search-params';
import type { ChurnBucket, ChurnReport, MovementRow } from '../types';
import { Footnote } from './Footnote';
import { MovementRows } from './MovementRows';
import { Panel, R, Table, TD, TH } from './Panel';
import { LoadError, Loading } from './parts';
import { StatsGrid, Tile } from './SummaryTiles';

const rate = (bp: number | null | undefined): string => {
  if (bp == null) return '–';
  return bp < 0 ? signedPctBp(bp) : pctBp(bp);
};

const period = (b: ChurnBucket, granularity: ChurnReport['granularity']): string =>
  granularity === 'month' ? monthFull(b.period) : dayLabel(b.period);

function Stats({ report, latest }: { report: ChurnReport; latest: ChurnBucket }) {
  const c = report.currency;
  const net = latest.net_mrr_churn_bp;
  return (
    <StatsGrid>
      <Tile
        label="Customers churned"
        value={String(latest.churned_customers)}
        delta={period(latest, report.granularity)}
      />
      <Tile
        label="Gross MRR churn"
        value={rate(latest.gross_mrr_churn_bp)}
        delta="Churn and contraction"
      />
      <Tile
        label="Net MRR churn"
        value={rate(net)}
        delta={
          net == null
            ? undefined
            : net < 0
              ? 'Expansion and reactivation outweigh it'
              : 'Churn and contraction outweigh expansion'
        }
        tone={net == null ? 'muted' : net < 0 ? 'good' : 'bad'}
      />
      <Tile
        label="Churned MRR"
        value={moneyFull(latest.churn_cents, c)}
        delta={`Contraction ${moneyFull(latest.contraction_cents, c)}`}
      />
    </StatsGrid>
  );
}

function Series({ report }: { report: ChurnReport }) {
  const c = report.currency;
  const th = (label: string, right = true) => <th className={cn(TH, right && R)}>{label}</th>;
  return (
    <Panel title="Churn by month" note="Rates are shares of the MRR at the start of the month">
      {report.series.length === 0 ? (
        <p className="text-fg-3">No churn data yet.</p>
      ) : (
        <Table>
          <thead>
            <tr>
              {th('Month', false)}
              {th('MRR at start')}
              {th('Customers churned')}
              {th('Churn')}
              {th('Contraction')}
              {th('Expansion')}
              {th('Reactivation')}
              {th('Gross churn')}
              {th('Net churn')}
            </tr>
          </thead>
          <tbody>
            {report.series.map((b) => (
              <tr key={b.period} className="group/row">
                <td className={TD}>{period(b, report.granularity)}</td>
                <td className={cn(TD, R)}>{moneyFull(b.start_mrr_cents, c)}</td>
                <td className={cn(TD, R)}>{String(b.churned_customers)}</td>
                <td className={cn(TD, R, 'text-bad-ink')}>{moneySigned(-b.churn_cents, c)}</td>
                <td className={cn(TD, R, 'text-bad-ink')}>
                  {moneySigned(-b.contraction_cents, c)}
                </td>
                <td className={cn(TD, R, 'text-good-ink')}>{moneySigned(b.expansion_cents, c)}</td>
                <td className={cn(TD, R, 'text-good-ink')}>
                  {moneySigned(b.reactivation_cents, c)}
                </td>
                <td className={cn(TD, R)}>{rate(b.gross_mrr_churn_bp)}</td>
                <td className={cn(TD, R)}>{rate(b.net_mrr_churn_bp)}</td>
              </tr>
            ))}
          </tbody>
        </Table>
      )}
    </Panel>
  );
}

function List({
  title,
  note,
  rows,
  empty,
}: {
  title: string;
  note?: string;
  rows: readonly MovementRow[];
  empty: string;
}) {
  return (
    <Panel title={title} {...(note ? { note } : {})}>
      {rows.length === 0 ? <p className="text-fg-3">{empty}</p> : <MovementRows rows={rows} />}
    </Panel>
  );
}

/**
 * The Churn tab (PRD-09 REV-FR-17; no mockup tab, so the mockup's stats, panels and tables):
 * the latest month's customer, gross and net MRR churn, the monthly series, and the churned and
 * reactivated customers. Churn inferred from missing payments reads "Payment stopped".
 */
export function ChurnTab({ source }: { source: string; search: RevenueSearch }) {
  const churn = useQuery(churnQuery(source));
  const summary = useQuery(summaryQuery(source));
  const report = churn.data;
  const latest = report?.series[report.series.length - 1];
  return (
    <div className="grid gap-4" data-revenue-tab="churn" data-revenue-source={source}>
      {report ? (
        <>
          {latest ? <Stats report={report} latest={latest} /> : null}
          <Series report={report} />
          <List
            title="Churned customers"
            note="Inferred churn reads “Payment stopped”"
            rows={report.churned}
            empty="No customers churned in this period."
          />
          <List
            title="Reactivated customers"
            rows={report.reactivated}
            empty="No customers came back in this period."
          />
        </>
      ) : (
        <Panel title="Churn">{churn.isError ? <LoadError what="Churn" /> : <Loading />}</Panel>
      )}
      <Footnote nonStripeBp={summary.data?.non_stripe_mrr_bp ?? 0} />
    </div>
  );
}
