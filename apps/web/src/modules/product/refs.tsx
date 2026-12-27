import { Icon } from '@wrapt/ui';
import { BadgeCheck, Gauge } from 'lucide-react';
import { PersonName, useEntity, type ChipIconProps, type RefComponentProps } from '@/shell/sdk';
import type { MetricView } from './types';

/** The chip's glyph: the certified badge for a certified metric, else the metric gauge. */
export function MetricChipIcon({ status }: ChipIconProps) {
  return <Icon icon={status === 'certified' ? BadgeCheck : Gauge} size={12} />;
}

function useMetric(refId: string): { metric: MetricView | undefined; failed: boolean } {
  const query = useEntity(refId);
  return {
    metric: query.isPlaceholderData ? undefined : (query.data as MetricView | undefined),
    failed: query.isError,
  };
}

function Summary({ metric }: { metric: MetricView }) {
  return (
    <div className="flex flex-col gap-1.5">
      <p className="text-md font-medium">{metric.name}</p>
      <p className="text-sm text-fg-2">{metric.sentence}</p>
      <p className="text-sm text-fg-2">
        {metric.status === 'certified'
          ? 'Certified'
          : metric.status === 'draft'
            ? 'Draft'
            : 'Deprecated'}{' '}
        · v{metric.current_version}
        {metric.owner_id ? (
          <>
            {' '}
            · Owner <PersonName userId={metric.owner_id} />
          </>
        ) : null}
      </p>
    </div>
  );
}

/** The peek body of a `MET-n` ref. */
export function MetricPeek({ refId }: RefComponentProps) {
  const { metric, failed } = useMetric(refId);
  if (failed) return <p className="text-md text-fg-2">Could not load this metric.</p>;
  if (!metric) return <p className="text-md text-fg-2">Loading…</p>;
  return <Summary metric={metric} />;
}

/** The hover card body of a `MET-n` ref. */
export function MetricHoverCard({ refId }: RefComponentProps) {
  const { metric, failed } = useMetric(refId);
  if (failed) return <p className="text-sm text-fg-2">Could not load this metric.</p>;
  if (!metric) return <p className="text-sm text-fg-2">Loading…</p>;
  return <Summary metric={metric} />;
}
