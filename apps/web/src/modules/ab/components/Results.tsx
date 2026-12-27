import { TimeSeriesChart } from '@wrapt/charts';
import type { Slot } from '@wrapt/charts';
import { cn } from '@wrapt/ui';
import { Panel, TD, TH } from '@/shell/sdk';
import { fmtN, GRADE_LABEL, pct, signedPct } from '../format';
import {
  axisPos,
  ciAxis,
  cumulativeSeries,
  fmtMeasure,
  GUARDRAIL_LABEL,
  guardrailRead,
  guardrailsOf,
  MEASURE_LABEL,
  measureOf,
  primaryOf,
  resultState,
  VERDICT_LABEL,
} from '../results-model';
import type {
  ComparisonResult,
  Experiment,
  ExperimentHealth,
  ExperimentResults,
  ResultSnapshot,
} from '../types';

const SLOT = (i: number): Slot => ([1, 2, 3, 4][i] ?? 1) as Slot;
const SERIES_COLOR = ['bg-s1', 'bg-s2', 'bg-s3', 'bg-s4'];

/** The mockup's `.stat`: label, value and a delta line. */
function Tile({
  label,
  value,
  delta,
  tone = 'muted',
}: {
  label: string;
  value: string;
  delta?: string | undefined;
  tone?: 'good' | 'muted';
}) {
  return (
    <div
      role="group"
      aria-label={label}
      className="flex min-w-0 flex-col gap-0.5 border-l border-line px-4 pt-[13px] pb-3 first:border-l-0 max-[760px]:border-t max-[760px]:border-l-0 max-[760px]:first:border-t-0"
    >
      <span className="text-xs text-fg-2">{label}</span>
      <span className="text-[22px] leading-[1.25] font-semibold tracking-[-0.02em]">{value}</span>
      {delta ? (
        <span className={cn('text-xs', tone === 'good' ? 'text-good-ink' : 'text-fg-2')}>
          {delta}
        </span>
      ) : null}
    </div>
  );
}

const nameOf = (e: Experiment, key: string): string =>
  e.variants.find((v) => v.key === key)?.name ?? key;

/** The tiles above the table: the lift with its 95% interval, the grade and the sample. */
function Tiles({
  e,
  snapshot,
  health,
}: {
  e: Experiment;
  snapshot: ResultSnapshot;
  health: ExperimentHealth | null | undefined;
}) {
  const primary = primaryOf(snapshot);
  const control = primary?.arms[0]?.variant_key ?? 'A';
  const cmp = primary?.comparisons.find((c) => c.status === 'ok') ?? primary?.comparisons[0];
  const state = resultState(snapshot, cmp);
  const manual = state.grade === 'manual';
  const grade = state.grade === 'manual' ? 'Manual' : GRADE_LABEL[state.grade];
  const units = primary?.arms.reduce((n, a) => n + a.units, 0) ?? 0;
  const planned = e.planned_units_per_arm;
  return (
    <div className="grid grid-cols-[repeat(auto-fit,minmax(170px,1fr))] rounded-lg border border-line bg-surface shadow-sm">
      <Tile
        label={`Lift, ${cmp?.variant_key ?? 'B'} vs ${control}`}
        value={cmp?.lift == null ? '–' : signedPct(cmp.lift)}
        delta={
          cmp?.ci_low == null || cmp.ci_high == null
            ? 'No estimate yet'
            : `95% interval ${signedPct(cmp.ci_low, 0)} to ${signedPct(cmp.ci_high, 0)}`
        }
      />
      <Tile
        label="Result"
        value={grade}
        delta={
          state.verdict
            ? (VERDICT_LABEL[state.verdict] ?? state.verdict)
            : state.frozen || manual
              ? undefined
              : 'No verdict until the plan is reached'
        }
        tone={state.verdict === 'significant_positive' ? 'good' : 'muted'}
      />
      {cmp?.chance_to_beat != null ? (
        <Tile
          label={`Chance ${cmp.variant_key} beats ${control}`}
          value={pct(cmp.chance_to_beat, 0)}
        />
      ) : null}
      <Tile
        label="Sample"
        value={health?.progress != null ? pct(health.progress, 0) : fmtN(units)}
        delta={
          planned
            ? `${fmtN(units)} of ${fmtN(planned * (primary?.arms.length ?? 2))} planned`
            : `${fmtN(units)} units`
        }
      />
    </div>
  );
}

/** The interval bar of one treatment arm (mockup `.ci`). */
function CiBar({ cmp, axis }: { cmp: ComparisonResult; axis: { lo: number; hi: number } }) {
  if (cmp.lift == null || cmp.ci_low == null || cmp.ci_high == null)
    return <span className="text-fg-3">No estimate</span>;
  const lo = axisPos(axis, cmp.ci_low);
  const hi = axisPos(axis, cmp.ci_high);
  return (
    <div
      className="relative h-6.5 min-w-35"
      title={`95% interval ${signedPct(cmp.ci_low)} to ${signedPct(cmp.ci_high)}`}
    >
      <span
        className="absolute top-0.5 bottom-0.5 w-px bg-axis"
        style={{ left: `${String(axisPos(axis, 0))}%` }}
      />
      <span
        className="absolute top-2.75 h-1 rounded-xs bg-s2/40"
        style={{ left: `${String(lo)}%`, width: `${String(hi - lo)}%` }}
      />
      <span
        className="absolute top-2 -ml-1.25 size-2.5 rounded-full bg-s2 shadow-[0_0_0_2px_var(--surface)]"
        style={{ left: `${String(axisPos(axis, cmp.lift))}%` }}
      />
    </div>
  );
}

/** The variants table (mockup `.var-tbl`): units, rate and the lift with its interval bar. */
function VariantsTable({ e, snapshot }: { e: Experiment; snapshot: ResultSnapshot }) {
  const primary = primaryOf(snapshot);
  if (!primary) return null;
  const axis = ciAxis(primary.comparisons);
  const control = primary.arms[0]?.variant_key;
  const measure = measureOf(e.metrics, primary);
  const lo = Math.round(axis.lo * 100);
  const hi = Math.round(axis.hi * 100);
  return (
    <div className="overflow-x-auto rounded-lg border border-line bg-surface shadow-sm">
      <table className="w-full border-collapse text-md" aria-label="Variants">
        <thead>
          <tr>
            <th className={TH}>Variant</th>
            <th className={cn(TH, 'text-right')}>Units</th>
            <th className={cn(TH, 'text-right')}>{MEASURE_LABEL[measure]}</th>
            <th
              className={TH}
            >{`Lift vs ${control ?? 'A'} (${signedPct(lo / 100, 0)} to ${signedPct(hi / 100, 0)})`}</th>
          </tr>
        </thead>
        <tbody>
          {primary.arms.map((arm, i) => {
            const cmp = primary.comparisons.find((c) => c.variant_key === arm.variant_key);
            return (
              <tr key={arm.variant_key} className="group/row">
                <td className={TD}>
                  <span className="flex items-center gap-2">
                    <i
                      className={cn('size-2.5 flex-none rounded-[3px]', SERIES_COLOR[i] ?? 'bg-s1')}
                    />
                    <b>{arm.variant_key}</b> {nameOf(e, arm.variant_key)}
                  </span>
                </td>
                <td className={cn(TD, 'text-right tabular-nums')}>{fmtN(arm.units)}</td>
                <td className={cn(TD, 'text-right tabular-nums')}>
                  {fmtMeasure(measure, arm.mean)}
                </td>
                <td className={TD}>
                  {arm.variant_key === control || !cmp ? (
                    <span className="text-fg-3">Control</span>
                  ) : (
                    <CiBar cmp={cmp} axis={axis} />
                  )}
                </td>
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

/** The cumulative curve per arm. The API's series are exposed units per day, so that is drawn. */
function CumulativeChart({ e, results }: { e: Experiment; results: ExperimentResults }) {
  const lines = cumulativeSeries(results.series);
  if (lines.every((l) => l.points.length === 0)) return null;
  return (
    <Panel title="Cumulative exposed units">
      <TimeSeriesChart
        title="Cumulative exposed units by variant"
        hideTitle
        endLabels
        series={lines.map((l, i) => ({
          id: l.key,
          label: nameOf(e, l.key),
          slot: SLOT(i),
          data: l.points,
        }))}
      />
    </Panel>
  );
}

/** The guardrails table (mockup `Guardrails`): the metric, each arm's rate and the read. */
function Guardrails({ e, snapshot }: { e: Experiment; snapshot: ResultSnapshot }) {
  const rows = guardrailsOf(snapshot);
  if (rows.length === 0) return null;
  return (
    <div className="flex flex-col gap-2.5">
      <h3 className="text-[13px] font-semibold">Guardrails</h3>
      <div className="overflow-x-auto rounded-lg border border-line bg-surface shadow-sm">
        <table className="w-full border-collapse text-md" aria-label="Guardrails">
          <thead>
            <tr>
              <th className={TH}>Metric</th>
              {rows[0]?.arms.map((a) => (
                <th key={a.variant_key} className={cn(TH, 'text-right')}>
                  {a.variant_key}
                </th>
              ))}
              <th className={TH}>Read</th>
            </tr>
          </thead>
          <tbody>
            {rows.map((m) => {
              const worst = guardrailRead(m);
              const measure = measureOf(e.metrics, m);
              return (
                <tr key={m.metric} className="group/row">
                  <td className={TD}>
                    {m.metric}
                    {measure === 'mean' ? (
                      <span className="text-fg-3"> ({MEASURE_LABEL.mean.toLowerCase()})</span>
                    ) : null}
                  </td>
                  {m.arms.map((a) => (
                    <td key={a.variant_key} className={cn(TD, 'text-right tabular-nums')}>
                      {fmtMeasure(measure, a.mean)}
                    </td>
                  ))}
                  <td className={TD}>
                    <span
                      className={cn(
                        'inline-flex h-5 items-center rounded-sm bg-sunken px-2 text-xs font-medium shadow-[inset_0_0_0_1px_var(--line)]',
                        worst === 'breached'
                          ? 'text-bad-ink'
                          : worst === 'at_risk'
                            ? 'text-warn-ink'
                            : 'text-fg-2',
                      )}
                    >
                      {GUARDRAIL_LABEL[worst]}
                    </span>
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>
    </div>
  );
}

/**
 * The results block (mockup `results`, PRD-08 §6 change 1): tiles with "Lift, B vs A" and its 95%
 * interval and `Interim` or `Decision-grade` (no "Chance B beats A" unless the owner setting
 * sends it), the variants table with the interval bar, the cumulative chart and the guardrails.
 */
export function Results({
  e,
  results,
  snapshot,
}: {
  e: Experiment;
  results: ExperimentResults;
  snapshot: ResultSnapshot;
}) {
  return (
    <>
      <Tiles e={e} snapshot={snapshot} health={results.health} />
      <VariantsTable e={e} snapshot={snapshot} />
      <CumulativeChart e={e} results={results} />
      <Guardrails e={e} snapshot={snapshot} />
    </>
  );
}
