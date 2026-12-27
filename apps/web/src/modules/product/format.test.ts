import { describe, expect, it } from 'vitest';
import {
  bucketStart,
  confidenceText,
  deltaText,
  effectText,
  effectTone,
  graphMin,
  grainWord,
  legendDate,
  rangeBounds,
  segmentLabel,
  valueText,
} from './format';

describe('metric value formats (DT6a F1)', () => {
  it('shows percent metrics as a percent and counts with grouping', () => {
    expect(valueText('percent', 0.336)).toBe('33.6%');
    expect(valueText('number', 298)).toBe('298');
    expect(valueText('number', 3390)).toBe('3,390');
  });

  it('changes percent metrics in pp and others in percent', () => {
    expect(deltaText('percent', 0.336, 0.321, 'week')).toBe('+1.5 pp vs previous week');
    expect(deltaText('number', 298, 281, 'week')).toBe('+6.0% vs previous week');
    expect(deltaText('number', 90, 100, 'day')).toBe('−10.0% vs previous day');
    expect(deltaText('percent', 0.3, 0.31, 'month')).toBe('−1.0 pp vs previous month');
  });

  it('has no change text without a base', () => {
    expect(deltaText('number', 5, 0, 'week')).toBeUndefined();
    expect(deltaText('number', 5, undefined, 'week')).toBeUndefined();
    expect(grainWord('week')).toBe('week');
  });

  it('colours a change by the metric direction', () => {
    expect(effectTone('increase', 1)).toBe('good');
    expect(effectTone('increase', -1)).toBe('bad');
    expect(effectTone('decrease', -1)).toBe('good');
    expect(effectTone('decrease', 1)).toBe('bad');
    expect(effectTone('increase', 0)).toBe('muted');
    expect(effectTone(undefined, 3)).toBe('muted');
  });

  it('writes an effect in pp for percent metrics and as a signed number otherwise', () => {
    expect(effectText('percent', 0.042)).toBe('+4.2 pp');
    expect(effectText('percent', -0.0125)).toBe('−1.3 pp');
    expect(effectText('number', 120)).toBe('+120');
    expect(effectText('number', -3.456)).toBe('−3.5');
    expect(effectText('number', 1234)).toBe('+1,234');
  });

  it('writes the confidence from the interval and the flags', () => {
    const base = { ci_low: 0.026, ci_high: 0.058, flags: [] as string[] };
    expect(confidenceText('percent', base)).toBe('pre/post (observational), ±1.6 pp');
    expect(
      confidenceText('percent', {
        ...base,
        flags: ['confounded', 'traffic_mix_changed:country', 'worth_ab_test', 'trend_disagrees'],
      }),
    ).toBe('pre/post (observational), ±1.6 pp, confounded, traffic mix changed, trend disagrees');
    expect(confidenceText('number', { ci_low: 10, ci_high: 30, flags: [] })).toBe(
      'pre/post (observational), ±10',
    );
    expect(confidenceText('percent', { flags: [] })).toBe('pre/post (observational)');
  });

  it('says no clear change, provisional and confounded in words', () => {
    expect(
      confidenceText('percent', {
        ci_low: -0.004,
        ci_high: 0.02,
        flags: [],
        no_clear_change: true,
      }),
    ).toBe('no clear change');
    expect(
      confidenceText('percent', {
        ci_low: 0.02,
        ci_high: 0.09,
        flags: ['confounded', 'traffic_mix_changed:country'],
        status: 'provisional',
      }),
    ).toBe('pre/post (observational), ±3.5 pp, confounded, traffic mix changed, provisional');
    expect(confidenceText('percent', { flags: [], status: 'confounded' })).toBe(
      'pre/post (observational), confounded',
    );
  });
});

describe('metric chart helpers (DT6a F1)', () => {
  it('floors a percent chart to a multiple of 5 points', () => {
    expect(graphMin('percent', [0.241, 0.336])).toBe(0.2);
    expect(graphMin('percent', [0.712, 0.78])).toBe(0.7);
    expect(graphMin('number', [182, 298])).toBe(0);
    expect(graphMin('percent', [])).toBe(0);
  });

  it('starts a bucket where the server does (UTC)', () => {
    expect(bucketStart('2026-09-30T14:00:00Z', 'week').toISOString()).toBe(
      '2026-09-28T00:00:00.000Z',
    );
    expect(bucketStart('2026-09-27T23:00:00Z', 'week').toISOString()).toBe(
      '2026-09-21T00:00:00.000Z',
    );
    expect(bucketStart('2026-09-30T14:00:00Z', 'day').toISOString()).toBe(
      '2026-09-30T00:00:00.000Z',
    );
    expect(bucketStart('2026-09-30T14:00:00Z', 'month').toISOString()).toBe(
      '2026-09-01T00:00:00.000Z',
    );
  });

  it('writes the legend date like the mockup', () => {
    expect(legendDate('2026-08-19T10:00:00Z', 'week')).toBe('Week of Aug 17');
    expect(legendDate('2026-08-19T10:00:00Z', 'day')).toBe('Aug 19');
    expect(legendDate('2026-08-19T10:00:00Z', 'month')).toBe('Aug 2026');
  });

  it('bounds a range by whole days, stable across a day', () => {
    const a = rangeBounds(12, Date.parse('2026-10-20T01:00:00Z'));
    const b = rangeBounds(12, Date.parse('2026-10-20T23:00:00Z'));
    expect(a).toEqual(b);
    expect(a.to).toBe('2026-10-21T00:00:00.000Z');
    expect(a.from).toBe('2026-07-29T00:00:00.000Z');
  });

  it('names a segment by its values', () => {
    expect(segmentLabel({ country: 'DE' }, 'Activation rate')).toBe('DE');
    expect(segmentLabel({ country: 'DE', plan: 'pro' }, 'Activation rate')).toBe('DE · pro');
    expect(segmentLabel({}, 'Activation rate')).toBe('Activation rate');
  });
});
