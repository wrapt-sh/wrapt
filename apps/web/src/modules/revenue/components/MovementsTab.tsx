import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { largestQuery, movementsQuery, summaryQuery } from '../api';
import type { RevenueSearch } from '../search-params';
import type { MovementRow } from '../types';
import { Activities } from './Activities';
import { Footnote } from './Footnote';
import { LargestMovements } from './LargestMovements';
import { MovementsPanel } from './MovementsPanel';
import { LoadError, Loading } from './parts';
import { Panel } from './Panel';
import { SegmentBar } from './SegmentBar';

/**
 * The MRR movements tab (mockup `vRevenue`, D22): the stacked bars with the net line, the largest
 * movements of the period and, when a movement is clicked, that customer's activities.
 */
export function MovementsTab({ source, search }: { source: string; search: RevenueSearch }) {
  const series = useQuery(movementsQuery(source));
  const largest = useQuery(largestQuery(source, search.segment));
  const summary = useQuery(summaryQuery(source));
  const [selected, setSelected] = useState<MovementRow | null>(null);
  return (
    <div className="grid gap-4" data-revenue-tab="movements" data-revenue-source={source}>
      <SegmentBar segment={search.segment} />
      {series.data ? (
        <MovementsPanel buckets={series.data.items} currency={series.data.currency} height={300} />
      ) : (
        <Panel title="MRR movements">
          {series.isError ? <LoadError what="The MRR movements" /> : <Loading />}
        </Panel>
      )}
      {largest.data ? (
        <LargestMovements list={largest.data} selected={selected} onSelect={setSelected} />
      ) : (
        <Panel title="Largest movements">
          {largest.isError ? <LoadError what="The largest movements" /> : <Loading />}
        </Panel>
      )}
      {selected ? (
        <Activities
          key={`${selected.customer.source}:${selected.customer.customer_id}`}
          row={selected}
          segment={search.segment}
          onClose={() => {
            setSelected(null);
          }}
        />
      ) : null}
      <Footnote nonStripeBp={summary.data?.non_stripe_mrr_bp ?? 0} />
    </div>
  );
}
