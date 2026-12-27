import {
  TimeSeriesChart,
  formatCompact,
  formatNumber,
  type Slot,
  type TimeSeries,
  type TimeSeriesPoint,
} from '@wrapt/charts';
import { Button, Input, SegmentedControl } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useEffect, useId, useMemo, useState } from 'react';
import { Panel, TD, TH } from '@/shell/sdk';
import {
  adHocQuery,
  catalogDimensionsQuery,
  catalogEventsQuery,
  dashboardsQuery,
  insightsQuery,
} from '../api';
import {
  MAX_SERIES,
  MEASURES,
  breakdownQuery,
  decodeRows,
  draftProblem,
  encodeRow,
  exploreFromQuery,
  formulaProblem,
  metricDraft,
  needsProperty,
  newRow,
  trendQuery,
  type ExploreState,
  type MeasureChoice,
  type SeriesRow,
} from '../explore';
import { humanise } from '../insight';
import { segmentLabel } from '../format';
import type { ProductSearch } from '../search-params';
import type {
  AdHocQuery,
  BreakdownResult,
  Grain,
  MetricSpec,
  Range,
  SavedInsight,
  TrendResult,
} from '../types';
import { useSetSearch } from '../use-set-search';
import { CsvButton } from './CsvButton';
import { SaveInsightDialog, SaveMetricDialog } from './ExploreSave';
import { Choice, Field, pickDashboard } from './insight-parts';
import { MetricControls } from './MetricControls';
import { ProductFrame } from './ProductFrame';

const QUERY_DELAY_MS = 300;
const MODES = [
  { value: 'trend', label: 'Trend' },
  { value: 'breakdown', label: 'Breakdown' },
] as const;
type Mode = (typeof MODES)[number]['value'];

/** The value after it has stopped changing for `ms`: typing sends one query, not one per key. */
function useSettled<T>(value: T, ms: number): T {
  const key = JSON.stringify(value);
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => {
      setSettled(value);
    }, ms);
    return () => {
      clearTimeout(timer);
    };
    // The key stands for the value: an equal value makes no new timer.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key, ms]);
  return settled;
}

const slotOf = (i: number): Slot => (i < 6 ? ((i + 1) as Slot) : 'other');
const day = (iso: string): string => iso.slice(0, 10);

/** `/product/explore`: trends and breakdowns over the C3 query API (PA-FR-29). */
export function ExploreTab({ search }: { search: ProductSearch }) {
  const setSearch = useSetSearch();
  const dashboards = useQuery(dashboardsQuery());
  const events = useQuery(catalogEventsQuery());
  const dimensions = useQuery(catalogDimensionsQuery());
  const namespace = pickDashboard(dashboards.data, search.dashboard)?.namespace;

  const seen = useMemo(
    () =>
      [...(events.data ?? [])].sort((a, b) => b.count - a.count || a.event.localeCompare(b.event)),
    [events.data],
  );
  // The query is in the URL (series, formula, split, range, grain, mode), so it is a link. A saved
  // trend or breakdown (`?insight=`) is the start until the first change, which writes it all out.
  const insights = useQuery(insightsQuery());
  const opened = search.insight
    ? insights.data?.items.find((i) => i.id === search.insight)
    : undefined;
  const fromInsight =
    search.series === undefined && opened ? exploreFromQuery(opened.query) : undefined;
  const urlRows = decodeRows(search.series);
  const rows: SeriesRow[] =
    urlRows ?? fromInsight?.rows ?? (seen[0] ? [newRow([], seen[0].event) as SeriesRow] : []);
  const [typed, setTyped] = useState<string>();
  const formula = typed ?? search.formula ?? fromInsight?.formula ?? '';
  const mode: Mode = search.mode ?? fromInsight?.mode ?? 'trend';
  const weeks = (search.range ?? fromInsight?.weeks ?? 12) as Range;
  const grain: Grain = search.grain ?? fromInsight?.grain ?? 'week';
  const split = search.split ?? fromInsight?.split;
  const insightPending =
    search.insight !== undefined && search.series === undefined && insights.isPending;
  // Any change leaves the opened insight and writes the whole view into the URL.
  const change = (patch: Parameters<typeof setSearch>[0]): void => {
    setSearch({
      ...(fromInsight
        ? {
            insight: undefined,
            series: rows.map(encodeRow),
            formula: formula === '' ? undefined : formula,
            mode: mode === 'trend' ? undefined : mode,
            grain: grain === 'week' ? undefined : grain,
            range: weeks === 12 ? undefined : weeks,
            split,
          }
        : {}),
      ...patch,
    });
  };
  const [saving, setSaving] = useState<'insight' | 'metric'>();
  const [saved, setSaved] = useState<string>();

  const ids = rows.map((r) => r.id);
  const formulaError = mode === 'trend' ? formulaProblem(formula, ids) : undefined;
  const state: ExploreState = {
    rows: mode === 'breakdown' ? rows.slice(0, 1) : rows,
    formula: mode === 'trend' && formulaError === undefined ? formula : '',
    grain,
    weeks,
    compare: mode === 'trend' && search.compare !== undefined,
    namespace,
    split,
  };
  const settled = useSettled(state, QUERY_DELAY_MS);
  const query: AdHocQuery | undefined =
    mode === 'trend'
      ? settled.rows.some((r) => r.event !== '')
        ? trendQuery(settled)
        : undefined
      : breakdownQuery(settled);
  const ready =
    !dashboards.isPending && !events.isPending && !insightPending && query !== undefined;
  const result = useQuery({
    ...adHocQuery(query ?? ({ kind: 'trend' } as AdHocQuery)),
    enabled: ready,
  });
  // Rows that are not ready (no property yet) leave the query out, so an empty series list waits.
  const empty = query?.kind === 'trend' && query.series.length === 0;

  const setRows = (next: SeriesRow[]): void => {
    setSaved(undefined);
    change({ series: next.map(encodeRow) });
  };
  const patch = (id: string, change: Partial<SeriesRow>): void => {
    setRows(rows.map((r) => (r.id === id ? { ...r, ...change } : r)));
  };

  const fields = (dimensions.data?.items ?? []).filter((d) => !d.name.includes('*'));
  const controls = (
    <div className="flex items-center gap-2">
      <SegmentedControl<Mode>
        label="Explore mode"
        value={mode}
        options={[...MODES]}
        onValueChange={(v) => {
          // The series stay when the mode changes, so a saved insight is written out first.
          change({ mode: v === 'trend' ? undefined : v, series: rows.map(encodeRow) });
        }}
      />
      <SavedInsights
        insights={(insights.data?.items ?? []).filter(
          (i) => i.kind === 'trend' || i.kind === 'breakdown',
        )}
        value={search.insight}
        onPick={(insight) => {
          setTyped(undefined);
          setSaved(undefined);
          setSearch({
            insight: insight.id,
            series: undefined,
            formula: undefined,
            split: undefined,
            range: undefined,
            grain: undefined,
            compare: undefined,
            mode: insight.kind === 'breakdown' ? 'breakdown' : undefined,
          });
        }}
      />
      <MetricControls
        range={weeks}
        grain={grain}
        segment={split}
        compare={search.compare !== undefined}
        dimensions={fields}
        onRange={(w) => {
          change({ range: w === 12 ? undefined : w });
        }}
        onGrain={(g) => {
          change({ grain: g === 'week' ? undefined : g });
        }}
        onSegment={(s) => {
          change({ split: s });
        }}
        onCompare={(on) => {
          change({ compare: on ? 'previous_period' : undefined });
        }}
      />
    </div>
  );

  const data = result.data;
  const waiting = dashboards.isPending || events.isPending || (ready && result.isPending);
  const chartStatus = result.isError
    ? 'error'
    : waiting
      ? 'loading'
      : !ready || empty
        ? 'empty'
        : 'ready';
  const failed = result.isError;
  const loading = ready && !failed && result.isPending;
  const trend: TrendResult | undefined = data?.kind === 'trend' ? data : undefined;
  const breakdown: BreakdownResult | undefined = data?.kind === 'breakdown' ? data : undefined;
  const table = tableOf(mode, trend, breakdown, split ?? 'event');
  const hasTable = table.rows.length > 0;

  const draft = mode === 'breakdown' ? { ...state, formula: '' } : state;
  const problem = draftProblem(draft);
  const hintId = useId();
  const firstUnit: NonNullable<MetricSpec['unit']> =
    rows[0]?.measure === 'unique_user' ? 'user' : 'account';

  return (
    <ProductFrame namespace={namespace} actions={controls}>
      <div className="grid gap-4">
        <Panel
          title="Series"
          actions={
            mode === 'trend' && rows.length < MAX_SERIES ? (
              <Button
                size="sm"
                onClick={() => {
                  const row = newRow(rows, seen[0]?.event ?? '');
                  if (row) setRows([...rows, row]);
                }}
              >
                Add series
              </Button>
            ) : undefined
          }
        >
          <div className="grid gap-2">
            {state.rows.map((r) => (
              <SeriesLine
                key={r.id}
                row={r}
                events={seen.map((e) => e.event)}
                removable={mode === 'trend' && rows.length > 1}
                onChange={(change) => {
                  patch(r.id, change);
                }}
                onRemove={() => {
                  setRows(rows.filter((x) => x.id !== r.id));
                }}
              />
            ))}
            {mode === 'trend' ? (
              <Field label="Formula" id="explore-formula" error={formulaError}>
                <Input
                  id="explore-formula"
                  placeholder="A / B"
                  value={formula}
                  aria-invalid={formulaError ? true : undefined}
                  aria-describedby={formulaError ? 'explore-formula-error' : undefined}
                  onChange={(e) => {
                    setTyped(e.target.value);
                    setSaved(undefined);
                    change({ formula: e.target.value === '' ? undefined : e.target.value });
                  }}
                  className="max-w-72"
                />
              </Field>
            ) : null}
          </div>
        </Panel>
        {mode === 'trend' ? (
          <Panel title="Trend">
            <TrendChart
              result={trend}
              status={chartStatus}
              grain={grain}
              compare={search.compare !== undefined}
              onRetry={() => void result.refetch()}
            />
          </Panel>
        ) : failed ? (
          <p role="alert" className="flex items-center gap-2 text-bad-ink">
            This query could not be run.
            <Button size="sm" onClick={() => void result.refetch()}>
              Retry
            </Button>
          </p>
        ) : null}
        <Panel
          title="Results"
          actions={
            <div className="flex items-center gap-2">
              <CsvButton
                name={['explore', mode, namespace ?? '']}
                header={table.header}
                rows={table.csv}
              />
              <Button
                size="sm"
                disabled={!hasTable || namespace === undefined}
                onClick={() => {
                  setSaving('insight');
                }}
              >
                Save as insight
              </Button>
              <Button
                size="sm"
                disabled={problem !== undefined || namespace === undefined}
                aria-describedby={problem ? hintId : undefined}
                onClick={() => {
                  setSaving('metric');
                }}
              >
                Save as metric draft
              </Button>
              {problem ? (
                <span id={hintId} className="sr-only">
                  {problem}
                </span>
              ) : null}
            </div>
          }
        >
          {saved ? (
            <p role="status" className="pb-2 text-sm text-fg-2">
              Saved {saved}
            </p>
          ) : null}
          {!hasTable ? (
            <p className="py-2 text-fg-3">
              {loading ? 'Loading' : failed ? '' : 'No data for this query.'}
            </p>
          ) : (
            <div className="overflow-x-auto">
              <table className="w-full border-collapse text-[12.5px]">
                <thead>
                  <tr>
                    {table.header.map((h, i) => (
                      <th key={h} className={`${TH}${i === 0 ? '' : ' text-right'}`}>
                        {h}
                      </th>
                    ))}
                  </tr>
                </thead>
                <tbody>
                  {table.rows.map((r) => (
                    <tr key={r[0]} className="group/row">
                      {r.map((cell, i) => (
                        <td key={i} className={`${TD}${i === 0 ? '' : ' text-right tabular-nums'}`}>
                          {cell}
                        </td>
                      ))}
                    </tr>
                  ))}
                </tbody>
              </table>
            </div>
          )}
        </Panel>
      </div>
      {saving === 'insight' && namespace !== undefined && query ? (
        <SaveInsightDialog
          kind={mode}
          namespace={namespace}
          query={query}
          onSaved={(made) => {
            setSaving(undefined);
            setSaved(made.name);
          }}
          onClose={() => {
            setSaving(undefined);
          }}
        />
      ) : null}
      {saving === 'metric' ? (
        <SaveMetricDialog
          defaultUnit={firstUnit}
          build={(name, unit) => metricDraft(draft, name, unit)}
          onClose={() => {
            setSaving(undefined);
          }}
        />
      ) : null}
    </ProductFrame>
  );
}

/** Opens a saved trend or breakdown (the insight picker of Funnels and Retention, for Explore). */
function SavedInsights({
  insights,
  value,
  onPick,
}: {
  insights: readonly SavedInsight[];
  value: string | undefined;
  onPick: (insight: SavedInsight) => void;
}) {
  if (insights.length === 0) return null;
  const NONE = '__none';
  return (
    <Choice
      label="Saved insight"
      value={value !== undefined && insights.some((i) => i.id === value) ? value : NONE}
      options={[
        { value: NONE, label: 'Saved insight…' },
        ...insights.map((i) => ({ value: i.id, label: i.name })),
      ]}
      onChange={(id) => {
        const found = insights.find((i) => i.id === id);
        if (found) onPick(found);
      }}
      className="h-7 w-auto min-w-40"
    />
  );
}

function SeriesLine({
  row,
  events,
  removable,
  onChange,
  onRemove,
}: {
  row: SeriesRow;
  events: readonly string[];
  removable: boolean;
  onChange: (change: Partial<SeriesRow>) => void;
  onRemove: () => void;
}) {
  const options = [...new Set([...events, ...(row.event ? [row.event] : [])])].map((e) => ({
    value: e,
    label: humanise(e),
  }));
  return (
    <div className="flex flex-wrap items-center gap-2">
      <span className="w-5 text-center text-[12.5px] font-medium text-fg-2">{row.id}</span>
      <Choice
        label={`Event ${row.id}`}
        value={row.event}
        options={options}
        onChange={(event) => {
          onChange({ event });
        }}
        className="h-7 w-auto min-w-52"
      />
      <Choice<MeasureChoice>
        label={`Measure ${row.id}`}
        value={row.measure}
        options={MEASURES}
        onChange={(measure) => {
          onChange({ measure });
        }}
        className="h-7 w-auto min-w-44"
      />
      {needsProperty(row.measure) ? (
        <Input
          aria-label={`Property ${row.id}`}
          placeholder="Property, such as amount"
          value={row.property}
          onChange={(e) => {
            onChange({ property: e.target.value });
          }}
          className="h-7 w-52"
        />
      ) : null}
      {removable ? (
        <Button size="sm" variant="ghost" aria-label={`Remove series ${row.id}`} onClick={onRemove}>
          Remove
        </Button>
      ) : null}
    </div>
  );
}

const seriesName = (s: TrendResult['series'][number]): string => {
  const own = s.id === 'formula' ? 'Formula' : (s.id ?? '');
  const seg = segmentLabel(s.segment, '');
  return seg === '' ? own : `${own} · ${seg}`;
};

interface ResultTable {
  header: string[];
  /** The rows as shown. */
  rows: string[][];
  /** The rows as CSV: raw numbers, ISO dates. */
  csv: string[][];
}

const num = (v: number | null | undefined): string => (v == null ? '' : String(v));

/** The result as the table under the chart: one row per bucket, or per breakdown value. */
function tableOf(
  mode: Mode,
  trend: TrendResult | undefined,
  breakdown: BreakdownResult | undefined,
  field: string,
): ResultTable {
  if (mode === 'trend' && trend) {
    const times = [...new Set(trend.series.flatMap((s) => s.points.map((p) => p.t)))].sort();
    const at = (s: TrendResult['series'][number], t: string): number | null | undefined =>
      s.points.find((p) => p.t === t)?.value;
    return {
      header: ['Date', ...trend.series.map(seriesName)],
      rows: times.map((t) => [
        day(t),
        ...trend.series.map((s) => {
          const v = at(s, t);
          return v == null ? '–' : formatNumber(v);
        }),
      ]),
      csv: times.map((t) => [day(t), ...trend.series.map((s) => num(at(s, t)))]),
    };
  }
  if (mode === 'breakdown' && breakdown) {
    const label = (r: BreakdownResult['rows'][number]): string =>
      Object.values(r.values).join(' · ');
    return {
      header: [field, 'A', 'Units'],
      rows: breakdown.rows.map((r) => [
        label(r),
        r.value == null ? '–' : formatNumber(r.value),
        r.units == null ? '–' : formatNumber(r.units),
      ]),
      csv: breakdown.rows.map((r) => [label(r), num(r.value), num(r.units)]),
    };
  }
  return { header: [], rows: [], csv: [] };
}

function TrendChart({
  result,
  status,
  grain,
  compare,
  onRetry,
}: {
  result: TrendResult | undefined;
  status: 'loading' | 'error' | 'empty' | 'ready';
  grain: Grain;
  compare: boolean;
  onRetry: () => void;
}) {
  const drawn: TimeSeries[] = (result?.series ?? []).map((s, i) => ({
    id: `s${String(i)}`,
    label: seriesName(s),
    slot: slotOf(i),
    data: s.points.map((p): TimeSeriesPoint => ({
      x: p.t,
      y: p.complete ? (p.value ?? null) : null,
    })),
  }));
  const cmp = compare ? result?.compare?.[0] : undefined;
  return (
    <TimeSeriesChart
      title="Trend"
      hideTitle
      height={260}
      variant="panel"
      status={drawn.length === 0 && status === 'ready' ? 'empty' : status}
      emptyMessage="No data for this query"
      errorMessage="This query could not be run."
      series={drawn}
      grain={grain}
      x={{ year: true }}
      yAxisFormat={formatCompact}
      yFormat={(v) => formatNumber(v)}
      onRetry={onRetry}
      {...(cmp
        ? {
            compare: {
              label: 'Previous period',
              data: cmp.points.map((p) => ({
                x: p.t,
                y: p.complete ? (p.value ?? null) : null,
              })),
            },
          }
        : {})}
    />
  );
}
