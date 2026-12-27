import { ChartViewToggle, TimeSeriesChart, type ChartView, type TimeSeries } from '@wrapt/charts';
import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { Panel } from '@/shell/sdk';
import { measurementQuery } from '../api';
import { pacingChartModel, unmeasuredCopy, type PacingChartModel } from '../measure-model';
import type { Campaign } from '../types';

/*
 * "Cumulative result vs pacing" (mockup `cpOverview`) through the shared chart kit. The API has
 * no per-day actual series and its pacing clock excludes paused days (ADR-0105), so the chart
 * draws only what the API states (plan decision 2): the target at the due date, the expected and
 * current values today, the dashed-in-words projection at the due date, and the straight pacing
 * line only for a linear curve with no paused days. Nothing is interpolated; the mockup's
 * day-by-day Actual area is a stated difference. The Table view lists the same points.
 */

const EMPTY = 'No data yet. The chart starts when the campaign launches.';

/** The chart's series from the authoritative points of the model. */
export function pacingSeries(model: PacingChartModel): TimeSeries[] {
  const at = (kind: 'target' | 'expected' | 'current' | 'projection') =>
    model.points.find((p) => p.kind === kind);
  const expected = at('expected');
  const current = at('current');
  const projection = at('projection');
  const target = at('target');
  const out: TimeSeries[] = [];
  if (expected) {
    // The line's ends and today's point, one value per day (a later point of a day replaces).
    const byDay = new Map<string, number>();
    if (model.expectedLine) {
      byDay.set(model.expectedLine.from.date, model.expectedLine.from.value);
      byDay.set(model.expectedLine.to.date, model.expectedLine.to.value);
    }
    byDay.set(expected.date, expected.value);
    out.push({
      id: 'expected',
      label: model.expectedLine ? 'Pacing line' : 'Expected today',
      slot: 'other',
      data: [...byDay.entries()].sort(([a], [b]) => a.localeCompare(b)).map(([x, y]) => ({ x, y })),
    });
  }
  if (current)
    out.push({
      id: 'current',
      label: 'Current',
      slot: 1,
      data: [{ x: current.date, y: current.value }],
    });
  if (projection && current) {
    out.push({
      id: 'projection',
      label: 'Projection',
      slot: 2,
      data: [
        { x: current.date, y: current.value },
        { x: projection.date, y: projection.value },
      ],
    });
  }
  if (target)
    out.push({
      id: 'target',
      label: 'Target',
      slot: 3,
      data: [{ x: target.date, y: target.value }],
    });
  return out;
}

export function PacingChart({ campaign }: { campaign: Campaign }) {
  const measurement = useQuery(measurementQuery(campaign.key));
  const [view, setView] = useState<ChartView>('chart');
  const m = measurement.data;
  const goal = m?.goal ?? null;
  const model =
    m !== undefined && goal !== null
      ? pacingChartModel({
          launchedAt: campaign.launched_at,
          asOf: m.as_of,
          goal,
          pacing: m.pacing ?? null,
        })
      : null;
  const reason =
    goal !== null && goal.state === 'unmeasured' ? unmeasuredCopy(goal.unmeasured_reason) : EMPTY;
  return (
    <Panel
      title="Cumulative result vs pacing"
      note="Only measured points are drawn"
      actions={model ? <ChartViewToggle view={view} onChange={setView} /> : null}
    >
      {model === null ? (
        <p role="status" className="py-6 text-center text-sm text-fg-3">
          {measurement.isPending ? 'Loading chart…' : reason}
        </p>
      ) : (
        <TimeSeriesChart
          title="Cumulative result vs pacing"
          hideTitle
          view={view}
          onViewChange={setView}
          series={pacingSeries(model)}
          area={false}
          height={200}
          x={{ year: true }}
          y={{ min: 0 }}
          endLabels
        />
      )}
    </Panel>
  );
}
