import { describe, expect, it } from 'vitest';
import {
  axisPos,
  ciAxis,
  cumulativeSeries,
  guardrailRead,
  guardrailsOf,
  fmtMeasure,
  measureOf,
  healthItems,
  isDecisionGrade,
  primaryOf,
  resultState,
  shownSnapshot,
} from './results-model';
import type { ResultSnapshot } from './types';

const snap = (id: string, at: string, grade: boolean, extra = {}): ResultSnapshot =>
  ({
    id,
    computed_at: at,
    decision_grade: grade,
    kind: grade ? 'decision_grade' : 'scheduled',
    phase: 1,
    stats: { label: 'Scheduled', metrics: [], ...extra },
  }) as unknown as ResultSnapshot;

describe('results model (DT10b B3)', () => {
  it('shows the frozen decision-grade snapshot, else the latest', () => {
    const interim = snap('a', '2026-10-10T00:00:00Z', false);
    const later = snap('b', '2026-10-12T00:00:00Z', false);
    const graded = snap('c', '2026-10-11T00:00:00Z', true);
    const pick = (snapshots: ResultSnapshot[]) =>
      shownSnapshot({ snapshots, alerts: [], series: [] })?.id;
    expect(pick([interim, later])).toBe('b');
    expect(pick([interim, graded, later])).toBe('c');
    expect(pick([])).toBeUndefined();
  });

  it('finds the primary and the guardrail metrics', () => {
    const s = snap('a', '2026-10-10T00:00:00Z', false, {
      metrics: [
        { metric: 'Checkout started', role: 'primary', arms: [], comparisons: [] },
        { metric: 'Refunds', role: 'guardrail', arms: [], comparisons: [] },
        { metric: 'Signups', role: 'secondary', arms: [], comparisons: [] },
      ],
    });
    expect(primaryOf(s)?.metric).toBe('Checkout started');
    expect(guardrailsOf(s).map((m) => m.metric)).toEqual(['Refunds']);
    expect(primaryOf(undefined)).toBeUndefined();
  });

  it('widens the interval axis past the mockup range only when the data needs it', () => {
    expect(ciAxis([])).toEqual({ lo: -0.2, hi: 0.4 });
    expect(ciAxis([{ ci_low: -0.5, ci_high: 0.1 } as never])).toEqual({ lo: -0.5, hi: 0.4 });
    expect(axisPos({ lo: -0.2, hi: 0.4 }, 0)).toBeCloseTo(33.33, 1);
    expect(axisPos({ lo: -0.2, hi: 0.4 }, 9)).toBe(100);
  });

  it('accumulates the daily exposures per arm', () => {
    const out = cumulativeSeries([
      {
        variant_key: 'A',
        points: [
          { date: '2026-10-06', units: 10 },
          { date: '2026-10-07', units: 5 },
        ],
      },
    ]);
    expect(out[0]?.points).toEqual([
      { x: '2026-10-06', y: 10 },
      { x: '2026-10-07', y: 15 },
    ]);
  });

  it('builds the health strip: progress, split, guardrails and freshness', () => {
    const items = healthItems(
      {
        arms: [{ variant_key: 'A', units: 4000 }],
        exposures: 'ok',
        progress: 0.62,
        planned_units_per_arm: 7200,
        plan_reached: false,
        srm: { alert: false, p: 0.43, p_min: 0.3 },
        exposure_gap: false,
      } as never,
      [],
      undefined,
      '2026-10-20T08:00:00Z',
    );
    expect(items.map((i) => [i.id, i.value, i.tone])).toEqual([
      ['progress', '62% of the plan, 7,200 per arm', 'muted'],
      ['srm', 'As planned, p = 0.43', 'good'],
      ['guardrails', 'None set', 'muted'],
      ['freshness', 'Oct 20', 'muted'],
    ]);
  });

  it('flags a sample ratio mismatch and a breached guardrail', () => {
    const s = snap('a', '2026-10-10T00:00:00Z', false, {
      metrics: [
        {
          metric: 'Refunds',
          role: 'guardrail',
          arms: [],
          comparisons: [{ guardrail: 'breached' }],
        },
      ],
    });
    const items = healthItems(
      { arms: [], exposures: 'ok', srm: { alert: true, p: 0.0004, p_min: 0.0004 } } as never,
      [],
      s,
      null,
    );
    expect(items.find((i) => i.id === 'srm')).toMatchObject({ tone: 'bad' });
    expect(items.find((i) => i.id === 'guardrails')).toMatchObject({
      value: 'Breached',
      tone: 'bad',
    });
  });
});

/** The shape the real endpoint sends once the plan was reached and a later refresh ran (service/snapshots.rs). */
const afterGrade = (over: Record<string, unknown> = {}): ResultSnapshot =>
  ({
    id: 'later',
    computed_at: '2026-10-21T00:00:00Z',
    decision_grade: false,
    kind: 'scheduled',
    phase: 1,
    stats: {
      label: 'After the decision-grade result',
      metrics: [
        {
          metric: 'Checkout started',
          role: 'primary',
          arms: [],
          comparisons: [{ status: 'ok', variant_key: 'B', lift: 0.1, ci_low: 0, ci_high: 0.2 }],
        },
      ],
      primary: {
        metric: 'Checkout started',
        variant_key: 'B',
        lift: 0.1,
        ci_low: 0,
        ci_high: 0.2,
        p_value: 0.01,
        verdict: 'significant_positive',
      },
    },
    ...over,
  }) as unknown as ResultSnapshot;

describe('resultState (DT10b)', () => {
  it('keeps a completed plan Decision-grade, with its frozen verdict, on a later snapshot', () => {
    expect(resultState(afterGrade())).toEqual({
      grade: 'decision_grade',
      frozen: true,
      verdict: 'significant_positive',
    });
  });

  it('also reads the final snapshot after the frozen look', () => {
    const s = afterGrade({
      kind: 'final',
      stats: { ...afterGrade().stats, label: 'Final: After the decision-grade result' },
    });
    expect(resultState(s).grade).toBe('decision_grade');
  });

  it('stays Interim, with no verdict, before the plan is reached', () => {
    const s = afterGrade({
      stats: {
        label: 'Interim',
        metrics: afterGrade().stats.metrics,
        primary: { ...afterGrade().stats.primary, verdict: 'interim' },
      },
    });
    expect(resultState(s)).toEqual({ grade: 'interim', frozen: false, verdict: undefined });
  });

  it('is Decision-grade for the graded snapshot itself and Manual for a manual one', () => {
    expect(resultState(snap('g', '2026-10-11T00:00:00Z', true)).grade).toBe('decision_grade');
    expect(resultState({ ...snap('m', '2026-10-11T00:00:00Z', false), kind: 'manual' }).grade).toBe(
      'manual',
    );
  });
});

describe('isDecisionGrade (DT10b)', () => {
  it('is true for the later look of a completed plan, false for an interim one', () => {
    expect(isDecisionGrade(afterGrade())).toBe(true);
    expect(isDecisionGrade(snap('i', '2026-10-10T00:00:00Z', false))).toBe(false);
    expect(isDecisionGrade(undefined)).toBe(false);
  });
});

describe('guardrail reads (DT10b)', () => {
  const guard = (comparisons: Record<string, unknown>[]) =>
    snap('g', '2026-10-10T00:00:00Z', false, {
      metrics: [{ metric: 'Refunds', role: 'guardrail', arms: [], comparisons }],
    });
  const read = (s: ResultSnapshot) =>
    healthItems({ arms: [], exposures: 'ok' } as never, [], s, null).find(
      (i) => i.id === 'guardrails',
    );

  it('is not "All clear" when a comparison has insufficient data or cannot be estimated', () => {
    expect(read(guard([{ status: 'insufficient_data', variant_key: 'B' }]))).toMatchObject({
      value: 'Insufficient data',
      tone: 'muted',
    });
    expect(read(guard([{ status: 'not_estimable', variant_key: 'B' }]))?.value).toBe(
      'Insufficient data',
    );
    expect(
      read(
        guard([
          { status: 'ok', variant_key: 'B', guardrail: 'pass' },
          { status: 'insufficient_data', variant_key: 'C' },
        ]),
      )?.value,
    ).toBe('Insufficient data');
  });

  it('says "All clear" only when every guardrail has an explicit passing result', () => {
    expect(read(guard([{ status: 'ok', variant_key: 'B', guardrail: 'pass' }]))).toMatchObject({
      value: 'All clear',
      tone: 'good',
    });
  });

  it('still reports a breach next to an unavailable comparison', () => {
    expect(
      read(
        guard([
          { status: 'ok', variant_key: 'B', guardrail: 'breached' },
          { status: 'insufficient_data', variant_key: 'C' },
        ]),
      )?.value,
    ).toBe('Breached');
  });

  it('reads one guardrail metric as breached, at risk, pass or unavailable', () => {
    const m = (c: Record<string, unknown>[]) =>
      ({ metric: 'x', role: 'guardrail', arms: [], comparisons: c }) as never;
    expect(guardrailRead(m([{ status: 'ok', guardrail: 'pass' }]))).toBe('pass');
    expect(guardrailRead(m([{ status: 'ok', guardrail: 'at_risk' }]))).toBe('at_risk');
    expect(guardrailRead(m([{ status: 'not_estimable' }]))).toBe('unavailable');
    expect(guardrailRead(m([]))).toBe('unavailable');
  });
});

describe('measures by metric type (DT10b)', () => {
  const metrics = [
    { name: 'Checkout started', key: 'checkout_started', metric_type: 'conversion' },
    { name: 'Events per user', key: 'events_per_user', metric_type: 'mean' },
    { name: 'Refund rate', key: 'refund_rate', metric_type: 'proportion' },
    { name: 'Free text', key: null, metric_type: null },
  ] as never;
  const arms = (...means: number[]) => means.map((mean, i) => ({ variant_key: 'AB'[i], mean }));
  const run = (metric: string, ...means: number[]) =>
    ({ metric, role: 'primary', arms: arms(...means), comparisons: [] }) as never;

  it('is a rate for conversion-like types and a mean for the others', () => {
    expect(measureOf(metrics, run('Checkout started', 0.12))).toBe('rate');
    expect(measureOf(metrics, run('Refund rate', 0.01))).toBe('rate');
    expect(measureOf(metrics, run('Events per user', 5))).toBe('mean');
  });

  it('reads a free-text metric as a rate only when every mean is a fraction', () => {
    expect(measureOf(metrics, run('Free text', 0.2, 0.3))).toBe('rate');
    expect(measureOf(metrics, run('Free text', 4.5, 5))).toBe('mean');
  });

  it('formats a rate as a percentage and a mean as a plain number', () => {
    expect(fmtMeasure('rate', 0.1234)).toBe('12.34%');
    expect(fmtMeasure('mean', 5)).toBe('5');
    expect(fmtMeasure('mean', 5.256)).toBe('5.26');
    expect(fmtMeasure('mean', 0.0004)).toBe('0.0004');
    expect(fmtMeasure('mean', 1234.5)).toBe('1,234.5');
  });
});
