import { ChartViewToggle, StackedBarChart, type ChartView } from '@wrapt/charts';
import { useState } from 'react';
import { moneyAxis, moneySigned, monthFull, monthShort } from '../format';
import type { MovementBucket } from '../types';
import { MOVEMENT_TYPES } from '../types';
import { Panel } from './Panel';
import { MovementLegend } from './parts';

const COLOR = {
  new: 'var(--mv-new)',
  expansion: 'var(--mv-exp)',
  reactivation: 'var(--mv-react)',
  contraction: 'var(--mv-contr)',
  churn: 'var(--mv-churn)',
} as const;

const VALUE = {
  new: (b: MovementBucket) => b.new_cents,
  expansion: (b: MovementBucket) => b.expansion_cents,
  reactivation: (b: MovementBucket) => b.reactivation_cents,
  contraction: (b: MovementBucket) => b.contraction_cents,
  churn: (b: MovementBucket) => b.churn_cents,
};

/**
 * The movements panel (mockup `movPanel`, used by the Overview at 230 px and the MRR movements tab
 * at 300 px): stacked bars per month by type, the dark net line, the legend.
 */
export function MovementsPanel({
  buckets,
  currency,
  height,
}: {
  buckets: readonly MovementBucket[];
  currency: string;
  height: number;
}) {
  const [view, setView] = useState<ChartView>('chart');
  const last = buckets[buckets.length - 1]?.period;
  return (
    <Panel
      title="MRR movements"
      note="Bars show each movement; the dark line is net new MRR"
      actions={<ChartViewToggle view={view} onChange={setView} />}
    >
      <MovementLegend />
      <StackedBarChart
        title="MRR movements by month"
        hideTitle
        height={height}
        view={view}
        onViewChange={setView}
        x={buckets.map((b) => b.period)}
        xFormat={monthShort}
        xFormatFull={(iso) => (iso === last ? `${monthFull(iso)}, to date` : monthFull(iso))}
        xHeader="Month"
        series={MOVEMENT_TYPES.map((t) => ({
          id: t.key,
          label: t.label,
          color: COLOR[t.key],
          values: buckets.map(VALUE[t.key]),
        }))}
        net={{ label: 'Net new MRR', values: buckets.map((b) => b.net_cents) }}
        valueFormat={(cents) => moneySigned(cents, currency)}
        axisFormat={(cents) => moneyAxis(cents, currency)}
      />
    </Panel>
  );
}
