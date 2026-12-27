import { cn } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Panel } from '@/shell/sdk';
import { funnelQuery } from '../api';
import { impressionRows, reachRows, type FunnelSourceRow } from '../import-model';
import { funnelRows, pipelinePerSpendText } from '../measure-model';
import type { Campaign } from '../types';
import { useAdSources } from './useAdSources';

const COLUMNS =
  'grid-cols-[120px_minmax(0,1fr)_90px_60px_60px] md:grid-cols-[170px_minmax(60px,1fr)_130px_80px_80px]';
const NUM = 'text-right tabular-nums';
const NO_RANGE = { start: null, end: null };

/**
 * The funnel (mockup `cpFunnel`): spend, reach, engagement, leads, qualified, pipeline and won,
 * each with its count, conversion from the stage before and cost each, in one company currency.
 * A stage that cannot be shown says why; spend that was never entered says so, never a zero.
 * Without the CRM revenue permission the won stage shows counts only.
 */
export function FunnelPanel({
  campaignKey,
  campaign = NO_RANGE,
}: {
  campaignKey: string;
  /** The campaign's dates, for the "latest 92 days" label of a platform's reach. */
  campaign?: Pick<Campaign, 'start' | 'end'>;
}) {
  const funnel = useQuery(funnelQuery(campaignKey));
  const sources = useAdSources(campaignKey);
  const data = funnel.data;
  const rows = data === undefined ? [] : funnelRows(data);
  // The source rows follow the Reach stage (mockup `cpFunnelSrc`): per object, never summed, then
  // impressions per platform. Only while the "Show ad sources" switch is on and the read is in.
  const imported = sources.on ? sources.summary.data : undefined;
  const sourceRows =
    imported === undefined
      ? []
      : [
          ...reachRows(imported.reach, campaign, sources.name),
          ...impressionRows(imported, sources.name),
        ];
  const reachAt = rows.findIndex((row) => row.key === 'reach');
  return (
    <Panel title="Funnel" note="From effort to revenue, by stage">
      {funnel.isError ? (
        <p role="alert" className="text-sm text-bad-ink">
          The funnel could not be loaded.
        </p>
      ) : data === undefined ? (
        <p role="status" className="text-sm text-fg-3">
          Loading funnel…
        </p>
      ) : (
        <div className="flex flex-col gap-3">
          <div role="table" aria-label="Funnel by stage" className="text-[12.5px]">
            <div role="row" className={cn('grid items-center gap-x-3 gap-y-2', COLUMNS)}>
              <span role="columnheader" className="text-fg-3">
                Stage
              </span>
              <span role="columnheader">
                <span className="sr-only">Share of the widest stage</span>
              </span>
              <span role="columnheader" className={cn('text-fg-3', NUM)}>
                Count
              </span>
              <span role="columnheader" className={cn('text-fg-3', NUM)}>
                Conversion
              </span>
              <span role="columnheader" className={cn('text-fg-3', NUM)}>
                Cost each
              </span>
            </div>
            {rows.flatMap((row, at) => [
              <div
                key={row.key}
                role="row"
                className={cn('mt-2 grid items-center gap-x-3 gap-y-2', COLUMNS)}
              >
                <span role="rowheader">{row.label}</span>
                <span role="cell" className="h-2 overflow-hidden rounded-[4px] bg-sunken">
                  {row.bar > 0 ? (
                    <i
                      aria-hidden="true"
                      style={{ width: `${String(row.bar)}%` }}
                      className="block h-full rounded-r-[4px] bg-s1"
                    />
                  ) : null}
                </span>
                <span role="cell" className={cn(NUM, !row.available && 'text-fg-3')}>
                  {row.value}
                </span>
                <span role="cell" className={cn(NUM, 'text-fg-2')}>
                  {row.conversion}
                </span>
                <span role="cell" className={cn(NUM, 'text-fg-2')}>
                  {row.cost}
                </span>
              </div>,
              ...(at === Math.max(reachAt, 0) ? sourceRows.map(sourceRow) : []),
            ])}
          </div>
          <p className="text-[12.5px] text-fg-3">{pipelinePerSpendText(data.pipeline_per_spend)}</p>
        </div>
      )}
    </Panel>
  );
}

/** A source row: label, the note in the bar column, the figure; no conversion or cost. */
function sourceRow(row: FunnelSourceRow) {
  return (
    <div
      key={`src:${row.key}`}
      role="row"
      className={cn('mt-2 grid items-center gap-x-3 gap-y-2', COLUMNS)}
    >
      <span role="rowheader" className="pl-3 text-fg-3">
        {row.label}
      </span>
      <span role="cell" className="text-[11.5px] leading-snug text-fg-3">
        {row.note}
      </span>
      <span role="cell" className={cn(NUM, row.value === null && 'text-fg-3')}>
        {row.valueText}
      </span>
      <span role="cell" />
      <span role="cell" />
    </div>
  );
}
