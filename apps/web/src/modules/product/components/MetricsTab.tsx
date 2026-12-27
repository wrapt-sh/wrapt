import {
  TimeSeriesChart,
  formatCompact,
  type ChartAnnotation,
  type Slot,
  type TimeSeries,
  type TimeSeriesPoint,
} from '@wrapt/charts';
import { toApiError } from '@wrapt/api-client/query';
import { useQuery } from '@tanstack/react-query';
import { useMemo, useRef, type ReactNode } from 'react';
import { usePeek, useShortcut } from '@/shell/sdk';
import {
  annotationsQuery,
  catalogDimensionsQuery,
  catalogMetricQuery,
  dashboardsQuery,
  impactQuery,
  metricSeriesQuery,
} from '../api';
import { isStoreUnavailable } from '../errors';
import { filtersOf, toFilterText } from '../filters';
import { bucketStart, graphMin, rangeBounds, segmentLabel, valueText } from '../format';
import type { ProductSearch } from '../search-params';
import type {
  Dashboard,
  Grain,
  MetricFormat,
  MetricQuery,
  MetricQueryResponse,
  Range,
  Series,
} from '../types';
import { AnnotationDrawer } from './AnnotationDrawer';
import { FilterChips } from './MetricFilters';
import { MetricControls } from './MetricControls';
import { MetricTabs } from './MetricTabs';
import { MetricWarnings } from './metric-parts';
import { NoDashboard } from './NoDashboard';
import { ProductFrame } from './ProductFrame';
import { StoreUnavailable } from './StoreUnavailable';
import { AnnotationLegend } from './AnnotationLegend';
import { pickDashboard } from './insight-parts';
import { RefChip } from './RefChip';
import { WhatMoved } from './WhatMoved';
import { useSetSearch } from '../use-set-search';

const DAY_MS = 24 * 3600 * 1000;

/** `/product`: the Metrics tab of the dashboard (the setting's, or `?dashboard=`). */
export function MetricsTab({ search }: { search: ProductSearch }) {
  const dashboards = useQuery(dashboardsQuery());
  const dashboard = pickDashboard(dashboards.data, search.dashboard);

  if (dashboards.isPending) {
    return (
      <ProductFrame>
        <p role="status" className="text-fg-3">
          Loading
        </p>
      </ProductFrame>
    );
  }
  if (dashboards.isError) {
    return (
      <ProductFrame>
        <p role="alert" className="text-bad-ink">
          The dashboards could not be loaded.
        </p>
      </ProductFrame>
    );
  }
  if (!dashboard) {
    return (
      <ProductFrame>
        {search.dashboard === undefined ? (
          <NoDashboard what="Metrics" />
        ) : (
          <p className="text-md">This dashboard does not exist.</p>
        )}
      </ProductFrame>
    );
  }
  return <Board dashboard={dashboard} search={search} />;
}

const placeholderPoints = (from: string, to: string, grain: Grain): TimeSeriesPoint[] => {
  const end = Date.parse(to);
  const out: TimeSeriesPoint[] = [];
  let at = bucketStart(from, grain);
  while (at.getTime() < end && out.length < 400) {
    out.push({ x: at.toISOString(), y: null });
    at =
      grain === 'month'
        ? new Date(Date.UTC(at.getUTCFullYear(), at.getUTCMonth() + 1, 1))
        : new Date(at.getTime() + (grain === 'week' ? 7 : 1) * DAY_MS);
  }
  return out;
};

const slotOf = (i: number): Slot => (i < 6 ? ((i + 1) as Slot) : 'other');

/**
 * An incomplete bucket is not drawn (`y: null`) but keeps its place on the time axis, so a change
 * made inside it is not clamped onto the last complete bucket.
 */
const dataOf = (series: Series): TimeSeriesPoint[] =>
  series.points.map((p) => ({ x: p.t, y: p.complete ? (p.value ?? null) : null }));

function Board({ dashboard, search }: { dashboard: Dashboard; search: ProductSearch }) {
  const setSearch = useSetSearch();
  const peek = usePeek();
  const keys = dashboard.cards.flatMap((c) => (c.kind === 'metric' ? [c.metric_key] : []));
  const selected = keys.find((k) => k === search.metric) ?? keys[0];
  const weeks: Range = search.range ?? 12;
  const namespace = dashboard.namespace;
  // One range for the series, the annotations and the readouts; whole days keep the keys stable.
  const bounds = useMemo(() => rangeBounds(weeks), [weeks]);

  const info = useQuery({ ...catalogMetricQuery(selected ?? ''), enabled: selected !== undefined });
  const metric = info.data;
  const format: MetricFormat = metric?.spec.format ?? 'number';
  const defaultGrain: Grain = metric?.spec.grain ?? 'week';
  const grain: Grain = search.grain ?? defaultGrain;

  const dimensions = useQuery(catalogDimensionsQuery());
  const filters = filtersOf(search.filter);
  const body: MetricQuery = {
    range: { last: `${String(weeks)}w` },
    grain,
    ...(filters.length > 0 ? { filters } : {}),
    ...(search.segment ? { segments: [search.segment] } : {}),
    ...(search.compare ? { compare: search.compare } : {}),
  };
  const series = useQuery({
    ...metricSeriesQuery(selected ?? '', body),
    enabled: metric !== undefined,
  });
  const annotations = useQuery(annotationsQuery({ namespace, ...bounds }));
  const impact = useQuery({
    ...impactQuery({ metric_key: selected ?? '', namespace, ...bounds }),
    enabled: metric !== undefined,
    // A 409 says the readouts are off for everyone; asking again changes nothing.
    retry: (count, error) => toApiError(error).status !== 409 && count < 2,
  });

  const controls = (
    <MetricControls
      range={weeks}
      grain={grain}
      segment={search.segment}
      compare={search.compare !== undefined}
      dimensions={(dimensions.data?.items ?? []).filter((d) => !d.name.includes('*'))}
      onRange={(w) => {
        setSearch({ range: w === 12 ? undefined : w });
      }}
      onGrain={(g) => {
        setSearch({ grain: g === defaultGrain ? undefined : g });
      }}
      onSegment={(s) => {
        setSearch({ segment: s });
      }}
      onCompare={(on) => {
        setSearch({ compare: on ? 'previous_period' : undefined });
      }}
      filterCount={filters.length}
      onAddFilter={(f) => {
        setSearch({ filter: [...(search.filter ?? []), toFilterText(f)] });
      }}
    />
  );

  const dated = [...(annotations.data?.items ?? [])].sort(
    (a, b) => Date.parse(a.at) - Date.parse(b.at),
  );
  // The marker under the pointer or the keyboard focus (its number), for `e`.
  const marker = useRef<number>(undefined);
  const metricGroup = useRef<HTMLDivElement>(null);
  useShortcut({
    id: 'product.explain-annotation',
    keys: 'e',
    scope: 'route:product',
    group: 'Product analytics',
    label: 'Explain the annotation under the pointer',
    when: () => marker.current !== undefined,
    run: () => {
      const hit = marker.current === undefined ? undefined : dated[marker.current - 1];
      if (hit && !hit.restricted) setSearch({ annotation: hit.id });
    },
  });
  // `m` moves focus to the metric picker, the tab strip of the dashboard's metrics.
  useShortcut({
    id: 'product.metric-picker',
    keys: 'm',
    scope: 'route:product',
    group: 'Product analytics',
    label: 'Choose a metric',
    run: () => {
      metricGroup.current?.querySelector<HTMLButtonElement>('button[aria-pressed="true"]')?.focus();
    },
  });

  if (selected === undefined) {
    return (
      <ProductFrame namespace={namespace} actions={controls}>
        <p className="text-md">This dashboard has no metric cards.</p>
      </ProductFrame>
    );
  }

  // Annotation markers numbered in date order, and the version markers beside them.
  const chartAnnotations: ChartAnnotation[] = [
    ...dated.map((a) => ({
      at: bucketStart(a.at, grain).toISOString(),
      label: a.restricted ? 'Restricted change' : a.label,
      ref: a.restricted ? undefined : (a.ref ?? undefined),
      inert: a.restricted || !a.ref,
    })),
    ...(series.data?.meta.definition_changes ?? []).map((c) => ({
      at: bucketStart(c.at, grain).toISOString(),
      label: `Definition changed to version ${String(c.version)}`,
      mark: `v${String(c.version)}`,
    })),
  ];

  const name = metric?.name ?? '';
  const response: MetricQueryResponse | undefined = series.data;
  const drawn: TimeSeries[] = (response?.series ?? []).map((s, i) => ({
    id: `s${String(i)}`,
    label: segmentLabel(s.segment, name),
    slot: slotOf(i),
    data: dataOf(s),
  }));
  const hasData = drawn.some((s) => s.data.some((p) => p.y !== null));
  const failed = info.isError || series.isError;
  const loading = !failed && (info.isPending || series.isPending);
  // With no values the chart still draws its time axis, so the markers have somewhere to stand.
  const plotted: TimeSeries[] = hasData
    ? drawn
    : [
        {
          id: 's0',
          label: name,
          slot: 1,
          data: placeholderPoints(bounds.from, bounds.to, grain),
        },
      ];
  const compareSeries = response?.compare?.[0];
  const values = [
    ...drawn.flatMap((s) => s.data.map((p) => p.y)),
    ...(compareSeries ? dataOf(compareSeries).map((p) => p.y) : []),
  ].filter((v): v is number => v !== null);
  const percent = format === 'percent';
  const yFormat = percent ? (v: number) => `${String(+(v * 100).toFixed(1))}%` : formatCompact;

  return (
    <ProductFrame namespace={namespace} actions={controls}>
      <div className="grid gap-4">
        <FilterChips
          filters={filters}
          onRemove={(text) => {
            setSearch({ filter: (search.filter ?? []).filter((t) => t !== text) });
          }}
        />
        <section aria-label="Metrics" className="min-w-0 rounded-lg border border-line bg-surface">
          <MetricTabs
            ref={metricGroup}
            keys={keys}
            selected={selected}
            onSelect={(key) => {
              setSearch({ metric: key === keys[0] ? undefined : key });
            }}
          />
          <MetricWarnings warnings={metric?.warnings} className="mx-3.5 mt-3" />
          <div
            className="px-3.5 pt-3 pb-3.5"
            onMouseOver={(e) => {
              marker.current = markerOf(e.target);
            }}
            onMouseOut={() => {
              marker.current = undefined;
            }}
            onFocus={(e) => {
              marker.current = markerOf(e.target);
            }}
            onBlur={() => {
              marker.current = undefined;
            }}
          >
            <TimeSeriesChart
              title={name || 'Metric'}
              hideTitle
              height={260}
              area
              variant="panel"
              status={loading ? 'loading' : 'ready'}
              series={plotted}
              grain={grain}
              x={{ year: true }}
              yAxisFormat={yFormat}
              y={{ min: graphMin(format, values) }}
              yFormat={(v) => valueText(format, v)}
              annotations={chartAnnotations}
              onAnnotationClick={(a) => {
                if (a.ref) void peek.open(a.ref);
              }}
              renderAnnotationTooltip={(a) => (
                <span className="inline-flex items-center gap-1.5">
                  <span>{a.label}</span>
                  {a.ref ? <RefChip refId={a.ref} /> : null}
                </span>
              )}
              {...(compareSeries
                ? {
                    compare: {
                      label: 'Previous period',
                      data: dataOf(compareSeries),
                    },
                  }
                : {})}
            />
            {failed && (isStoreUnavailable(series.error) || isStoreUnavailable(info.error)) ? (
              <StoreUnavailable what="This metric" />
            ) : failed ? (
              <Notice role="alert">
                Could not load this metric.{' '}
                <button
                  type="button"
                  className="text-accent-ink hover:underline"
                  onClick={() => {
                    void info.refetch();
                    void series.refetch();
                  }}
                >
                  Retry
                </button>
              </Notice>
            ) : !loading && !hasData ? (
              <Notice role="status">No data for this period</Notice>
            ) : null}
            <AnnotationLegend annotations={dated} grain={grain} />
          </div>
        </section>
        {impact.data && metric ? (
          <WhatMoved
            metricName={metric.name.toLowerCase()}
            format={format}
            direction={metric.direction}
            readouts={impact.data.items}
            restricted={impact.data.restricted ?? []}
            annotations={dated}
          />
        ) : null}
      </div>
      {search.annotation ? (
        <AnnotationDrawer
          id={search.annotation}
          onClose={() => {
            setSearch({ annotation: undefined });
          }}
        />
      ) : null}
    </ProductFrame>
  );
}

/** The number of the annotation marker an event came from, if it came from one. */
function markerOf(target: EventTarget): number | undefined {
  const n = (target as Element).closest('[data-annotation]')?.getAttribute('data-annotation');
  return n === null || n === undefined || n === '' ? undefined : Number(n);
}

function Notice({ role, children }: { role: 'alert' | 'status'; children: ReactNode }) {
  return (
    <p role={role} className="mt-2 text-center text-[12.5px] text-fg-3">
      {children}
    </p>
  );
}
