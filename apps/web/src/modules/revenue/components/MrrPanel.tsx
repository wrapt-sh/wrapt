import { ChartViewToggle, TimeSeriesChart, type ChartView } from '@wrapt/charts';
import { cn } from '@wrapt/ui';
import { useState } from 'react';
import { moneyAxis, moneyFull, monthFull, monthShort } from '../format';
import type { RevenueSummary } from '../types';
import { Panel } from './Panel';

type Basis = 'mrr' | 'arr';

/** The mockup's `.seg`: a pill group of buttons, the current one raised. */
function Segment<V extends string>({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: V;
  options: readonly { value: V; label: string }[];
  onChange: (value: V) => void;
}) {
  return (
    <span
      role="group"
      aria-label={label}
      className="inline-flex gap-0.5 rounded-sm bg-hover p-0.5 text-xs"
    >
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          aria-pressed={value === o.value}
          className={cn(
            'cursor-pointer rounded-[4px] border-0 px-2 py-0.5 text-fg-3 hover:text-fg',
            value === o.value && 'bg-surface text-fg shadow-sm',
          )}
          onClick={() => {
            onChange(o.value);
          }}
        >
          {o.label}
        </button>
      ))}
    </span>
  );
}

/**
 * The MRR panel (mockup `rev-mrr`): the last twelve months as a line with its area, with the
 * MRR / ARR toggle (ARR is MRR x 12, computed by the server). The chart kit can mark annotations
 * (CRM wins, test starts); the summary read carries none yet, so none are drawn.
 */
export function MrrPanel({ summary }: { summary: RevenueSummary }) {
  const [basis, setBasis] = useState<Basis>('mrr');
  const [view, setView] = useState<ChartView>('chart');
  const currency = summary.currency;
  const last = summary.mrr_series[summary.mrr_series.length - 1]?.period;
  return (
    <Panel
      title="MRR"
      note="Last 12 months"
      actions={
        <>
          <Segment
            label="Basis"
            value={basis}
            options={[
              { value: 'mrr', label: 'MRR' },
              { value: 'arr', label: 'ARR' },
            ]}
            onChange={setBasis}
          />
          <ChartViewToggle view={view} onChange={setView} />
        </>
      }
    >
      <TimeSeriesChart
        title={basis === 'mrr' ? 'MRR by month' : 'ARR by month'}
        hideTitle
        grain="month"
        height={230}
        view={view}
        onViewChange={setView}
        series={[
          {
            id: basis,
            label: basis === 'mrr' ? 'MRR' : 'ARR',
            slot: 1,
            data: summary.mrr_series.map((p) => ({
              x: p.period,
              y: basis === 'mrr' ? p.mrr_cents : p.arr_cents,
            })),
          },
        ]}
        yFormat={(cents) => moneyFull(cents, currency)}
        axisFormat={(cents) => moneyAxis(cents, currency)}
        xFormat={monthShort}
        xFormatFull={(iso) => (iso === last ? `${monthFull(iso)}, to date` : monthFull(iso))}
      />
    </Panel>
  );
}
