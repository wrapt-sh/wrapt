import { useQuery } from '@tanstack/react-query';
import { summaryQuery } from '../api';
import { useSearchPatch } from '../hooks/useRevenueSearch';
import type { RevenueSearch } from '../search-params';
import type { RevenueSummary } from '../types';
import { CashPanel } from './CashPanel';
import { Footnote } from './Footnote';
import { MovementsPanel } from './MovementsPanel';
import { MrrPanel } from './MrrPanel';
import { LoadError, Loading } from './parts';
import { SummaryTiles } from './SummaryTiles';
import { TopWins } from './TopWins';

/**
 * The Overview tab (mockup `vRevenue`, D22): six tiles, the MRR chart and the movements panel, Top
 * wins and Cash collected, then the footnote. One read, `GET /revenue/summary`, for the page's
 * source.
 */
export function OverviewTab({ source }: { source: string; search: RevenueSearch }) {
  const summary = useQuery(summaryQuery(source));
  const data = summary.data;
  return (
    <div className="grid gap-4" data-revenue-tab="overview" data-revenue-source={source}>
      {data ? (
        <OverviewBody data={data} />
      ) : summary.isError ? (
        <LoadError what="The Overview" />
      ) : (
        <Loading />
      )}
    </div>
  );
}

function OverviewBody({ data }: { data: RevenueSummary }) {
  const patch = useSearchPatch<RevenueSearch>();
  return (
    <>
      <SummaryTiles summary={data} />
      <div className="grid grid-cols-2 gap-4 max-[1000px]:grid-cols-1">
        <MrrPanel summary={data} />
        <MovementsPanel buckets={data.movement_series} currency={data.currency} height={230} />
      </div>
      <div className="grid grid-cols-2 gap-4 max-[1000px]:grid-cols-1">
        <TopWins wins={data.top_wins} to={data.to} currency={data.currency} />
        <CashPanel
          windows={data.cash}
          currency={data.currency}
          onOpen={() => {
            patch({ tab: 'cash' });
          }}
        />
      </div>
      <Footnote nonStripeBp={data.non_stripe_mrr_bp} />
    </>
  );
}
