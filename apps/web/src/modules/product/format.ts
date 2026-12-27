import { formatDay, formatDayFull, formatNumber, percent, pp, signedPercent } from '@wrapt/charts';
import type { Grain, ImpactReadout, MetricFormat } from './types';

/*
 * The pure text and number rules of the Metrics tab (DT6a F1): the mockup's `fmtN`, `pct`,
 * `signed`, the "pp" changes of percent metrics, and the bucket arithmetic the annotation markers
 * and the legend need. Everything here is UTC, like the server's buckets.
 */

const MINUS = '−';
const DAY_MS = 24 * 3600 * 1000;

const isPercent = (format: MetricFormat): boolean => format === 'percent';

/** `33.6%` for a percent metric (the series carries a ratio), `3,390` otherwise. */
export function valueText(format: MetricFormat, value: number): string {
  return isPercent(format) ? percent(value, 1) : formatNumber(value);
}

/** `week` in "vs previous week"; the grain names its own bucket. */
export const grainWord = (grain: Grain): string => grain;

/**
 * The change of the last complete bucket against the one before it, with its suffix:
 * `+1.5 pp vs previous week` for percent metrics, `+6.0% vs previous week` otherwise. `undefined`
 * when there is nothing to compare with (a missing or zero previous value for a relative change).
 */
export function deltaText(
  format: MetricFormat,
  last: number | undefined,
  previous: number | undefined,
  grain: Grain,
): string | undefined {
  if (last === undefined || previous === undefined) return undefined;
  const text = isPercent(format)
    ? pp(last - previous)
    : previous === 0
      ? undefined
      : signedPercent(last / previous - 1);
  return text === undefined ? undefined : `${text} vs previous ${grainWord(grain)}`;
}

export type Tone = 'good' | 'bad' | 'muted';

/** Good or bad by the metric's `direction`; no change, or no direction, is muted. */
export function effectTone(direction: string | null | undefined, delta: number): Tone {
  if (delta === 0 || (direction !== 'increase' && direction !== 'decrease')) return 'muted';
  return delta > 0 === (direction === 'increase') ? 'good' : 'bad';
}

const trimmed = (n: number): string => {
  const abs = Math.abs(n);
  return formatNumber(abs, abs < 100 ? 1 : 0).replace(/\.0$/, '');
};

/** `+4.2 pp` for a percent metric, a signed number in the metric's own unit otherwise. */
export function effectText(format: MetricFormat, estimate: number): string {
  if (isPercent(format)) return pp(estimate);
  const negative = estimate < 0 && trimmed(estimate) !== '0';
  return (negative ? MINUS : '+') + trimmed(estimate);
}

const FLAG_TEXT: Record<string, string> = {
  confounded: 'confounded',
  trend_disagrees: 'trend disagrees',
};

/** The words for a readout flag; `worth_ab_test` is a link, not a flag, and has none. */
export function flagText(flag: string): string | undefined {
  if (flag === 'worth_ab_test') return undefined;
  if (flag.startsWith('traffic_mix_changed')) return 'traffic mix changed';
  return FLAG_TEXT[flag] ?? flag.replaceAll('_', ' ');
}

/**
 * `pre/post (observational), ±1.6 pp` and the flags after it (`confounded`, `traffic mix changed`,
 * `provisional`), or `no clear change` when the interval includes 0.
 */
export function confidenceText(
  format: MetricFormat,
  readout: Pick<ImpactReadout, 'ci_low' | 'ci_high' | 'flags'> &
    Partial<Pick<ImpactReadout, 'status' | 'no_clear_change'>>,
): string {
  const parts: string[] = [];
  if (readout.no_clear_change === true) parts.push('no clear change');
  else {
    parts.push('pre/post (observational)');
    const { ci_low: low, ci_high: high } = readout;
    if (low != null && high != null) {
      const half = (high - low) / 2;
      parts.push(isPercent(format) ? `±${(half * 100).toFixed(1)} pp` : `±${trimmed(half)}`);
    }
  }
  const flags = readout.flags.map(flagText).filter((t): t is string => t !== undefined);
  if (readout.status === 'confounded') flags.push('confounded');
  if (readout.status === 'provisional') flags.push('provisional');
  return [...parts, ...new Set(flags)].join(', ');
}

/** The mockup's y floor: percent charts start at a multiple of 5 points below the minimum. */
export function graphMin(format: MetricFormat, values: readonly number[]): number {
  if (!isPercent(format) || values.length === 0) return 0;
  return (Math.floor((Math.min(...values) * 100) / 5) * 5) / 100;
}

/** The start of the bucket a moment falls in (weeks start on Monday, like the server's). */
export function bucketStart(at: string | Date, grain: Grain): Date {
  const d = new Date(typeof at === 'string' ? Date.parse(at) : at.getTime());
  const day = Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), d.getUTCDate());
  if (grain === 'day') return new Date(day);
  if (grain === 'month') return new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), 1));
  return new Date(day - ((d.getUTCDay() + 6) % 7) * DAY_MS);
}

/** `Week of Aug 17`, `Aug 19` or `Aug 2026`: the date part of a legend entry. */
export function legendDate(at: string, grain: Grain): string {
  if (grain === 'week') return formatDayFull(bucketStart(at, 'week'), { grain: 'week' });
  return formatDay(bucketStart(at, grain), { grain });
}

/** The range of the annotation and impact queries: whole UTC days, so the keys stay stable. */
export function rangeBounds(weeks: number, now: number = Date.now()): { from: string; to: string } {
  const to = Math.floor(now / DAY_MS) * DAY_MS + DAY_MS;
  return {
    from: new Date(to - weeks * 7 * DAY_MS).toISOString(),
    to: new Date(to).toISOString(),
  };
}

/** The series name of a segment: its values, or the metric's name for the total. */
export function segmentLabel(segment: Readonly<Record<string, string>>, fallback: string): string {
  const values = Object.values(segment);
  return values.length > 0 ? values.join(' · ') : fallback;
}

/** The end (exclusive) of the period that starts at `start`: a day, a week or a calendar month. */
export function periodEnd(start: Date, period: 'day' | 'week' | 'month'): Date {
  if (period === 'month')
    return new Date(Date.UTC(start.getUTCFullYear(), start.getUTCMonth() + 1, 1));
  return new Date(start.getTime() + (period === 'week' ? 7 : 1) * DAY_MS);
}

/** `Aug 24` for a day or week cohort, `Aug 2026` for a month cohort. */
export function cohortLabel(at: string, period: 'day' | 'week' | 'month'): string {
  return formatDay(bucketStart(at, period), { grain: period === 'month' ? 'month' : 'day' });
}
