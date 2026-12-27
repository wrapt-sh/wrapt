import { fmtDate, fmtN, pct } from './format';
import type {
  ComparisonResult,
  ExperimentMetric,
  ExperimentAlert,
  ExperimentHealth,
  ExperimentResults,
  ExposureSeries,
  MetricResult,
  ResultSnapshot,
} from './types';

/**
 * The snapshot the page shows: the decision-grade one when there is one (it is frozen and carries
 * the verdict), else the latest by time. `manual` snapshots count like any other.
 */
export function shownSnapshot(results: ExperimentResults): ResultSnapshot | undefined {
  const graded = results.snapshots.filter((s) => s.decision_grade);
  const pool = graded.length > 0 ? graded : results.snapshots;
  return [...pool].sort((a, b) => Date.parse(b.computed_at) - Date.parse(a.computed_at))[0];
}

export interface ResultState {
  /** `manual` for entered results; `decision_grade` once the plan was reached, also on later looks. */
  grade: 'manual' | 'decision_grade' | 'interim';
  /** The authoritative decision-grade look exists (this snapshot, or an earlier one it repeats). */
  frozen: boolean;
  /** The frozen verdict of the primary metric; `undefined` while interim. */
  verdict: string | undefined;
}

/** The label the server gives the looks after the frozen one (`service/snapshots.rs`). */
const AFTER_GRADE = 'After the decision-grade result';

/**
 * What a snapshot says about the plan. The results endpoint returns the newest snapshot of each
 * metric, so once the plan is reached the shown snapshot is often a later look: it has
 * `decision_grade: false`, no comparison verdict, the post-grade label and the frozen verdict
 * repeated in `stats.primary.verdict` (`interim` when nothing is frozen). The plan stays
 * Decision-grade with its verdict.
 */
export function resultState(s: ResultSnapshot, cmp?: ComparisonResult): ResultState {
  const repeated = s.stats.primary?.verdict;
  const frozenVerdict = repeated !== undefined && repeated !== 'interim' ? repeated : undefined;
  const frozen =
    s.kind !== 'manual' &&
    (s.decision_grade || s.stats.label.includes(AFTER_GRADE) || frozenVerdict !== undefined);
  return {
    grade: s.kind === 'manual' ? 'manual' : frozen ? 'decision_grade' : 'interim',
    frozen,
    verdict: cmp?.verdict ?? (frozen ? frozenVerdict : undefined),
  };
}

/** A frozen decision-grade result exists: the graded snapshot itself or a later look repeating it. */
export const isDecisionGrade = (s: ResultSnapshot | undefined): boolean =>
  s !== undefined && (s.decision_grade || resultState(s).frozen);

export const primaryOf = (s: ResultSnapshot | undefined): MetricResult | undefined =>
  s?.stats.metrics.find((m) => m.role === 'primary');

export const guardrailsOf = (s: ResultSnapshot | undefined): MetricResult[] =>
  s?.stats.metrics.filter((m) => m.role === 'guardrail') ?? [];

export type GuardrailRead = 'breached' | 'at_risk' | 'pass' | 'unavailable';

const EXPLICIT = ['breached', 'at_risk', 'pass'];

/**
 * The read of one guardrail metric. A comparison the server could not judge (`insufficient_data`,
 * `not_estimable`) has no `guardrail` value and is never a pass: the metric is `unavailable`
 * unless another comparison already breached or is at risk.
 */
export function guardrailRead(m: MetricResult): GuardrailRead {
  const reads = m.comparisons.map((c) => c.guardrail ?? '');
  if (reads.includes('breached')) return 'breached';
  if (reads.includes('at_risk')) return 'at_risk';
  if (reads.length === 0 || reads.some((r) => !EXPLICIT.includes(r))) return 'unavailable';
  return 'pass';
}

export const GUARDRAIL_LABEL: Record<string, string> = {
  pass: 'No change',
  unavailable: 'Insufficient data',
  at_risk: 'At risk',
  breached: 'Breached',
};

export const VERDICT_LABEL: Record<string, string> = {
  significant_positive: 'Significant gain',
  significant_negative: 'Significant loss',
  inconclusive: 'Inconclusive',
};

/** The axis of the interval bars: at least -20% to +40% like the mockup, wider when the data is. */
export function ciAxis(comparisons: readonly ComparisonResult[]): { lo: number; hi: number } {
  let lo = -0.2;
  let hi = 0.4;
  for (const c of comparisons) {
    if (c.ci_low != null) lo = Math.min(lo, c.ci_low);
    if (c.ci_high != null) hi = Math.max(hi, c.ci_high);
  }
  return { lo, hi };
}

/** Position of `x` on the axis in percent, clamped to the bar. */
export const axisPos = (axis: { lo: number; hi: number }, x: number): number =>
  ((Math.max(axis.lo, Math.min(axis.hi, x)) - axis.lo) / (axis.hi - axis.lo)) * 100;

/** Daily exposures per arm turned into running totals, the cumulative curve of the chart. */
export function cumulativeSeries(series: readonly ExposureSeries[]): {
  key: string;
  points: { x: string; y: number }[];
}[] {
  return series.map((s) => {
    let total = 0;
    return {
      key: s.variant_key,
      points: s.points.map((p) => {
        total += p.units;
        return { x: p.date, y: total };
      }),
    };
  });
}

export interface HealthItem {
  id: 'progress' | 'srm' | 'guardrails' | 'freshness';
  label: string;
  value: string;
  tone: 'good' | 'bad' | 'warn' | 'muted';
}

/**
 * The health strip (PRD-08 §6, ABT-FR-24 to 27): progress to the plan, the sample ratio check,
 * the guardrails and how fresh the numbers are.
 */
export function healthItems(
  health: ExperimentHealth | null | undefined,
  alerts: readonly ExperimentAlert[],
  snapshot: ResultSnapshot | undefined,
  healthAt: string | null | undefined,
): HealthItem[] {
  const open = (kind: string) => alerts.some((a) => a.kind === kind && !a.resolved_at);
  const progress: HealthItem = !health
    ? { id: 'progress', label: 'Progress', value: 'Not started', tone: 'muted' }
    : health.exposures === 'unavailable'
      ? { id: 'progress', label: 'Progress', value: 'Exposure counts unavailable', tone: 'warn' }
      : {
          id: 'progress',
          label: 'Progress',
          value:
            health.progress == null
              ? `${fmtN(health.arms.reduce((n, a) => n + a.units, 0))} exposed`
              : `${pct(health.progress, 0)} of the plan${
                  health.planned_units_per_arm
                    ? `, ${fmtN(health.planned_units_per_arm)} per arm`
                    : ''
                }`,
          tone: health.plan_reached ? 'good' : 'muted',
        };
  const srm: HealthItem = !health?.srm
    ? { id: 'srm', label: 'Sample split', value: 'No data yet', tone: 'muted' }
    : health.srm.alert || open('srm')
      ? {
          id: 'srm',
          label: 'Sample split',
          value: `Sample ratio mismatch, p = ${health.srm.p.toPrecision(2)}`,
          tone: 'bad',
        }
      : {
          id: 'srm',
          label: 'Sample split',
          value: `As planned, p = ${health.srm.p.toPrecision(2)}`,
          tone: 'good',
        };
  const reads = guardrailsOf(snapshot).map(guardrailRead);
  const guardrails: HealthItem =
    reads.includes('breached') || open('guardrail')
      ? { id: 'guardrails', label: 'Guardrails', value: 'Breached', tone: 'bad' }
      : reads.includes('at_risk')
        ? { id: 'guardrails', label: 'Guardrails', value: 'At risk', tone: 'warn' }
        : reads.includes('unavailable')
          ? { id: 'guardrails', label: 'Guardrails', value: 'Insufficient data', tone: 'muted' }
          : reads.length > 0
            ? { id: 'guardrails', label: 'Guardrails', value: 'All clear', tone: 'good' }
            : { id: 'guardrails', label: 'Guardrails', value: 'None set', tone: 'muted' };
  const at = snapshot?.computed_at ?? healthAt;
  const freshness: HealthItem = {
    id: 'freshness',
    label: 'Updated',
    value: at ? fmtDate(at) : 'Not yet',
    tone: health?.exposure_gap ? 'warn' : 'muted',
  };
  return [progress, srm, guardrails, freshness];
}

export type Measure = 'rate' | 'mean';

/** The catalog types the server analyses as a conversion (`kind_of` in the backend). */
const RATE_TYPES = ['proportion', 'conversion', 'unique', 'retention'];

/**
 * Whether a metric's arm values are rates (shown as percentages) or means per unit. The
 * experiment's metric types decide; a free-text metric has no type, so it is a rate only when
 * every arm value is a fraction.
 */
export function measureOf(
  metrics: readonly Pick<ExperimentMetric, 'name' | 'key' | 'metric_type'>[],
  m: MetricResult,
): Measure {
  const type = metrics.find((x) => x.name === m.metric || x.key === m.metric)?.metric_type;
  if (type) return RATE_TYPES.includes(type) ? 'rate' : 'mean';
  return m.arms.every((a) => a.mean >= 0 && a.mean <= 1) ? 'rate' : 'mean';
}

/** A rate as a percentage, a mean as a plain number (more digits for a small one). */
export function fmtMeasure(measure: Measure, v: number): string {
  if (measure === 'rate') return pct(v, 2);
  return v.toLocaleString('en-US', { maximumFractionDigits: Math.abs(v) < 1 ? 4 : 2 });
}

export const MEASURE_LABEL: Record<Measure, string> = { rate: 'Rate', mean: 'Mean per unit' };
