import { Button, SegmentedControl, Spinner } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import {
  viewerHistoryQuery,
  type ViewerHistory as History,
  type ViewerPoint,
  type ViewerRange,
} from '../../presence/history-api';

const RANGES: readonly ViewerRange[] = ['day', 'week', 'month'];
const SPAN: Record<ViewerRange, string> = {
  day: 'last day',
  week: 'last week',
  month: 'last month',
};
const W = 220;
const H = 44;

const plural = (n: number, one: string): string => `${String(n)} ${one}${n === 1 ? '' : 's'}`;

/** "Peak 5 viewers, 2 editors in the last day": counts only, never names. */
export function summarize(items: readonly ViewerPoint[], range: ViewerRange): string {
  const viewers = Math.max(...items.map((p) => p.peak_viewers));
  const editors = Math.max(...items.map((p) => p.peak_editors));
  return `Peak ${plural(viewers, 'viewer')}, ${plural(editors, 'editor')} in the ${SPAN[range]}`;
}

/** The sparkline's polyline points (mockup `bdPeopleHTML`): peak viewers per point, scaled to the max. */
export function sparkPoints(items: readonly ViewerPoint[]): string {
  const max = Math.max(1, ...items.map((p) => p.peak_viewers));
  const step = items.length > 1 ? W / (items.length - 1) : 0;
  return items
    .map((p, i) => {
      const x = items.length > 1 ? i * step : W / 2;
      return `${x.toFixed(1)},${(H - 3 - (p.peak_viewers / max) * (H - 8)).toFixed(1)}`;
    })
    .join(' ');
}

function Spark({ data, range }: { data: History; range: ViewerRange }) {
  const [hover, setHover] = useState<number | null>(null);
  const items = data.items;
  const summary = summarize(items, range);
  const max = Math.max(1, ...items.map((p) => p.peak_viewers));
  const step = items.length > 1 ? W / (items.length - 1) : 0;
  const at = (i: number): number => (items.length > 1 ? i * step : W / 2);
  const hovered = hover === null ? undefined : items[hover];
  return (
    <>
      <svg
        viewBox={`0 0 ${String(W)} ${String(H)}`}
        className="h-11 w-full text-accent"
        role="img"
        aria-label={summary}
        data-slot="viewer-spark"
        onMouseLeave={() => {
          setHover(null);
        }}
        onMouseMove={(event) => {
          const box = event.currentTarget.getBoundingClientRect();
          if (box.width === 0) return;
          const x = ((event.clientX - box.left) / box.width) * W;
          let best = 0;
          items.forEach((_, i) => {
            if (Math.abs(at(i) - x) < Math.abs(at(best) - x)) best = i;
          });
          setHover(best);
        }}
      >
        {items.length > 1 ? (
          <polyline
            points={sparkPoints(items)}
            fill="none"
            stroke="currentColor"
            strokeWidth="1.6"
            strokeLinejoin="round"
            strokeLinecap="round"
          />
        ) : null}
        {items.map((p, i) => (
          <circle
            key={p.at}
            cx={at(i)}
            cy={H - 3 - (p.peak_viewers / max) * (H - 8)}
            r={hover === i || items.length === 1 ? 2.5 : 0}
            fill="currentColor"
          />
        ))}
      </svg>
      <p className="m-0 text-sm text-fg-3" data-slot="viewer-tooltip" aria-hidden="true">
        {hovered
          ? `${new Date(hovered.at).toLocaleString()}: ${plural(hovered.peak_viewers, 'viewer')}, ${plural(hovered.peak_editors, 'editor')}`
          : ' '}
      </p>
      <p className="m-0 text-sm text-fg-3" data-slot="viewer-summary">
        {summary}. Counts only, no names.
      </p>
    </>
  );
}

/**
 * Viewer count history for the people popover (mockup `bd-vp`): Day, Week and Month tabs and a
 * sparkline of the peak viewers per point. Aggregates only; no person is named or identified.
 */
export function ViewerHistory({ boardKey }: { boardKey: string }) {
  const [range, setRange] = useState<ViewerRange>('day');
  const query = useQuery(viewerHistoryQuery(boardKey, range));
  const items = query.data?.items ?? [];
  return (
    <div className="flex flex-col gap-2" data-slot="viewer-history">
      <div className="flex items-center justify-between text-base">
        <b className="font-semibold">Viewers</b>
        <SegmentedControl
          label="Range"
          value={range}
          options={RANGES.map((key) => ({
            value: key,
            label: `${key[0]?.toUpperCase() ?? ''}${key.slice(1)}`,
          }))}
          onValueChange={setRange}
        />
      </div>
      {query.isPending ? (
        <p className="m-0 flex items-center gap-2 text-sm text-fg-3" role="status">
          <Spinner /> Loading viewers
        </p>
      ) : query.isError ? (
        <div role="alert" className="flex items-center gap-2 text-sm">
          <span>Could not load the viewer history.</span>
          <Button
            size="sm"
            variant="ghost"
            onClick={() => {
              void query.refetch();
            }}
          >
            Retry
          </Button>
        </div>
      ) : items.length === 0 ? (
        <p className="m-0 text-sm text-fg-3" data-slot="viewer-empty">
          No one has had this board open in the {SPAN[range]}.
        </p>
      ) : (
        <Spark data={query.data} range={range} />
      )}
    </div>
  );
}
