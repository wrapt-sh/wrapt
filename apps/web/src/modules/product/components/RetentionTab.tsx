import { Heatmap, TimeSeriesChart, percent, type HeatmapRow, type TimeSeries } from '@wrapt/charts';
import { Button, SegmentedControl } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useState, type ReactNode } from 'react';
import { Panel } from '@/shell/sdk';
import { adHocQuery, annotationsQuery, catalogMetricsQuery } from '../api';
import { cohortLabel, periodEnd } from '../format';
import { asQuery, retentionOf, returnNote } from '../insight';
import type { ProductSearch } from '../search-params';
import type { Annotation, CohortResultRow, RetentionQuery, SavedInsight } from '../types';
import { useSetSearch } from '../use-set-search';
import { AnnotationLegend } from './AnnotationLegend';
import { InsightPicker, useCanEdit, useInsightSelection } from './insight-parts';
import { CsvButton } from './CsvButton';
import { ProductFrame } from './ProductFrame';
import { RefChip } from './RefChip';
import { RetentionEditDialog } from './RetentionEditDialog';

const VIEWS = [
  { value: 'heatmap', label: 'Heatmap' },
  { value: 'curve', label: 'Curve' },
] as const;
const LETTER = { day: 'D', week: 'W', month: 'M' } as const;
/** The row header column: the mockup's 76 px, widened when a row carries a change marker. */
const LABEL_WIDTH = 76;
const MARKED_LABEL_WIDTH = 168;
/** The curve's x axis is categorical (W0..W7): consecutive days stand in for the periods. */
const CURVE_ORIGIN = Date.UTC(2000, 0, 3);
const DAY_MS = 24 * 3600 * 1000;

function Message({ role, children }: { role?: 'alert' | 'status'; children: ReactNode }) {
  return (
    <ProductFrame>
      <p {...(role ? { role } : {})} className={role === 'alert' ? 'text-bad-ink' : 'text-fg-3'}>
        {children}
      </p>
    </ProductFrame>
  );
}

/** `/product/retention`: the retention insight of the dashboard (mockup `vProduct`, retention tab). */
export function RetentionTab({ search }: { search: ProductSearch }) {
  const sel = useInsightSelection('retention', search);
  if (sel.status === 'loading') return <Message role="status">Loading</Message>;
  if (sel.status === 'error')
    return <Message role="alert">The retention tables could not be loaded.</Message>;
  if (sel.missing) return <Message>This retention table does not exist.</Message>;
  if (!sel.selected) return <Message>There is no retention table on this dashboard yet.</Message>;
  return (
    <RetentionView
      insight={sel.selected}
      insights={sel.insights}
      namespace={sel.dashboard?.namespace}
      search={search}
    />
  );
}

/** The cohorts of the total (no breakdown value), oldest first. */
const totals = (rows: readonly CohortResultRow[]): CohortResultRow[] =>
  rows.filter((r) => !r.segment).sort((a, b) => Date.parse(a.cohort) - Date.parse(b.cohort));

/** The size-weighted mean share at each period: returning units over the units that could return. */
export function curveOf(rows: readonly CohortResultRow[], periods: number): (number | null)[] {
  return Array.from({ length: periods }, (_, i) => {
    let returning = 0;
    let size = 0;
    for (const r of rows) {
      const share = r.share[i];
      if (share === null || share === undefined) continue;
      returning += share * r.size;
      size += r.size;
    }
    return size > 0 ? returning / size : null;
  });
}

function RetentionView({
  insight,
  insights,
  namespace,
  search,
}: {
  insight: SavedInsight;
  insights: readonly SavedInsight[];
  namespace: string | undefined;
  search: ProductSearch;
}) {
  const setSearch = useSetSearch();
  const canEdit = useCanEdit(insight);
  const [editing, setEditing] = useState(false);
  const query = retentionOf(insight);
  const result = useQuery({
    ...adHocQuery(asQuery(query as RetentionQuery)),
    enabled: query !== undefined,
  });
  const metrics = useQuery({ ...catalogMetricsQuery(), enabled: query !== undefined });

  const period = query?.period ?? 'week';
  const cohorts = result.data?.kind === 'retention' ? totals(result.data.cohorts) : [];
  // Annotations over the cohort range, numbered in date order like the Metrics tab (PA-FR-35).
  const first = cohorts[0];
  const last = cohorts[cohorts.length - 1];
  const bounds =
    first && last
      ? {
          from: new Date(first.cohort).toISOString(),
          to: periodEnd(new Date(last.cohort), period).toISOString(),
        }
      : undefined;
  const annotations = useQuery({
    ...annotationsQuery({ namespace, ...(bounds ?? {}) }),
    enabled: bounds !== undefined,
  });
  const dated = [...(annotations.data?.items ?? [])].sort(
    (a, b) => Date.parse(a.at) - Date.parse(b.at),
  );

  if (!query) return <Message>This insight is not a retention table.</Message>;

  const view = search.view ?? 'heatmap';
  const metricName =
    'metric' in query.return
      ? metrics.data?.items.find((m) => 'metric' in query.return && m.key === query.return.metric)
          ?.name
      : undefined;
  const periods = query.periods;
  const cols = Array.from({ length: periods }, (_, i) => `${LETTER[period]}${String(i)}`);
  const marked = (row: CohortResultRow): { n: number; annotation: Annotation }[] => {
    const start = Date.parse(row.cohort);
    const end = periodEnd(new Date(row.cohort), period).getTime();
    return dated.flatMap((a, i) => {
      const at = Date.parse(a.at);
      return at >= start && at < end ? [{ n: i + 1, annotation: a }] : [];
    });
  };
  const byId = new Map(cohorts.map((r) => [r.cohort, r]));
  const rows: HeatmapRow[] = cohorts.map((r) => ({
    id: r.cohort,
    label: cohortLabel(r.cohort, period),
    size: r.size,
    values: cols.map((_, i) => {
      const share = r.share[i];
      return share === null || share === undefined ? null : share * 100;
    }),
  }));
  const anyMarked = cohorts.some((r) => marked(r).length > 0);

  const curve = curveOf(cohorts, periods);
  const series: TimeSeries[] = [
    {
      id: 'all',
      label: 'All cohorts',
      slot: 1,
      data: curve.map((y, i) => ({ x: new Date(CURVE_ORIGIN + i * DAY_MS).toISOString(), y })),
    },
  ];

  const failed = result.isError;
  const loading = !failed && result.isPending;
  const controls = (
    <div className="flex items-center gap-2">
      <InsightPicker
        label="Retention table"
        insights={insights}
        selected={insight}
        onChange={(id) => {
          setSearch({ insight: id === insights[0]?.id ? undefined : id });
        }}
      />
      <SegmentedControl
        label="Retention view"
        value={view}
        options={VIEWS}
        onValueChange={(v) => {
          setSearch({ view: v === 'heatmap' ? undefined : v });
        }}
      />
    </div>
  );

  return (
    <ProductFrame namespace={namespace} actions={controls}>
      <Panel
        title={insight.name}
        note={returnNote(query, query.unit, metricName)}
        actions={
          <div className="flex items-center gap-2">
            <CsvButton
              name={['retention', insight.name]}
              header={['Cohort', 'Size', ...cols]}
              rows={cohorts.map((r) => [
                r.cohort.slice(0, 10),
                String(r.size),
                ...cols.map((_, i) => {
                  const share = r.share[i];
                  return share === null || share === undefined ? '' : String(share);
                }),
              ])}
            />
            <Button
              size="sm"
              onClick={() => {
                setEditing(true);
              }}
            >
              Edit
            </Button>
          </div>
        }
      >
        {view === 'curve' ? (
          <TimeSeriesChart
            title={`${insight.name}, mean retention`}
            hideTitle
            height={260}
            area
            status={failed ? 'error' : loading ? 'loading' : 'ready'}
            onRetry={() => void result.refetch()}
            series={series}
            variant="panel"
            x={{ label: (_x, i) => `${LETTER[period]}${String(i)}` }}
            yAxisFormat={(v) => `${String(Math.round(v * 100))}%`}
            y={{ min: 0, max: 1 }}
            yFormat={(v) => percent(v, 1)}
            summary={`Mean share of cohorts returning by ${period}, weighted by cohort size: ${curve
              .map((v, i) => `${cols[i] ?? ''} ${v === null ? 'none' : percent(v, 0)}`)
              .join(', ')}.`}
          />
        ) : (
          <Heatmap
            title={insight.name}
            hideTitle
            rows={rows}
            cols={cols}
            labelWidth={anyMarked ? MARKED_LABEL_WIDTH : LABEL_WIDTH}
            status={failed ? 'error' : loading ? 'loading' : 'ready'}
            onRetry={() => void result.refetch()}
            cellTitle={(row, i) => {
              const share = byId.get(row.id)?.share[i];
              return `${row.label} cohort, ${query.period} ${String(i)}: ${
                share === null || share === undefined ? '–' : percent(share, 0)
              } active`;
            }}
            renderRowMarker={(row) => {
              const hits = byId.has(row.id) ? marked(byId.get(row.id) as CohortResultRow) : [];
              return hits.length === 0 ? null : (
                <span className="inline-flex items-center gap-1.5">
                  {hits.map(({ n, annotation }) => (
                    <span
                      key={annotation.id}
                      title={annotation.restricted ? 'Restricted change' : annotation.label}
                      className="inline-flex items-center gap-1"
                    >
                      <b className="font-mono text-fg">{n}</b>
                      {!annotation.restricted && annotation.ref ? (
                        <RefChip refId={annotation.ref} />
                      ) : null}
                    </span>
                  ))}
                </span>
              );
            }}
          />
        )}
        {view === 'heatmap' ? (
          <AnnotationLegend annotations={dated} grain={period === 'day' ? 'day' : period} />
        ) : null}
      </Panel>
      <RetentionEditDialog
        open={editing}
        insight={insight}
        query={query}
        canEdit={canEdit}
        onClose={() => {
          setEditing(false);
        }}
        onSaved={(saved) => {
          setEditing(false);
          if (saved.id !== insight.id) setSearch({ insight: saved.id });
        }}
      />
    </ProductFrame>
  );
}
