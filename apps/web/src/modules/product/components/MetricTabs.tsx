import { cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { BadgeCheck } from 'lucide-react';
import type { Ref } from 'react';
import { catalogMetricQuery, metricSeriesQuery } from '../api';
import { deltaText, effectTone, valueText } from '../format';
import type { Grain, MetricFormat, MetricView } from '../types';

/** How far back a tab looks: enough buckets for two complete ones and the open one. */
const TAB_RANGE: Record<Grain, string> = { day: '4d', week: '4w', month: '120d' };

export interface MetricTabsProps {
  keys: readonly string[];
  selected: string;
  onSelect: (key: string) => void;
  ref?: Ref<HTMLDivElement>;
}

/**
 * The mockup's `.metric-tabs`: one button per metric card of the dashboard with its label, the
 * last complete bucket's value and the change against the bucket before it. Selecting one is a
 * view option (`?metric=`), so the buttons are toggles, not a route.
 */
export function MetricTabs({ keys, selected, onSelect, ref }: MetricTabsProps) {
  return (
    <div
      ref={ref}
      role="group"
      aria-label="Metrics on this dashboard"
      className="flex overflow-x-auto border-b border-line"
    >
      {keys.map((key) => (
        <MetricTab key={key} metricKey={key} on={key === selected} onSelect={onSelect} />
      ))}
    </div>
  );
}

const TAB =
  'flex min-w-37.5 cursor-pointer flex-col gap-px border-b-2 px-3.5 pt-2.5 pb-[9px] text-left';

function MetricTab({
  metricKey,
  on,
  onSelect,
}: {
  metricKey: string;
  on: boolean;
  onSelect: (key: string) => void;
}) {
  const info = useQuery(catalogMetricQuery(metricKey));
  const metric = info.data;
  const grain: Grain = metric?.spec.grain ?? 'week';
  const series = useQuery({
    ...metricSeriesQuery(metricKey, { range: { last: TAB_RANGE[grain] }, grain }),
    enabled: metric !== undefined,
  });
  const points = (series.data?.series[0]?.points ?? []).filter((p) => p.complete);
  const last = points[points.length - 1]?.value ?? undefined;
  const previous = points[points.length - 2]?.value ?? undefined;
  const format: MetricFormat = metric?.spec.format ?? 'number';
  const delta = deltaText(format, last, previous, grain);
  const tone = effectTone(
    metric?.direction,
    last !== undefined && previous !== undefined ? last - previous : 0,
  );

  return (
    <button
      type="button"
      aria-pressed={on}
      onClick={() => {
        onSelect(metricKey);
      }}
      className={cn(TAB, on ? 'border-accent' : 'border-transparent', 'group')}
    >
      <span className="flex items-center gap-1 text-[12px] text-fg-2 group-hover:text-fg">
        {metric ? metric.name : info.isError ? 'Metric unavailable' : ' '}
        {metric ? <Certified metric={metric} /> : null}
      </span>
      <span className="text-[18px] font-semibold tracking-[-0.015em]">
        {last === undefined ? '–' : valueText(format, last)}
      </span>
      <span
        className={cn(
          'text-[12px]',
          tone === 'good' ? 'text-good-ink' : tone === 'bad' ? 'text-bad-ink' : 'text-fg-3',
        )}
      >
        {delta ?? ' '}
      </span>
    </button>
  );
}

function Certified({ metric }: { metric: MetricView }) {
  if (metric.status !== 'certified') return null;
  return (
    <span className="inline-flex text-accent-ink" title="Certified metric">
      <BadgeCheck size={12} aria-hidden="true" />
      <span className="sr-only">Certified</span>
    </span>
  );
}
