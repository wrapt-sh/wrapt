import { scaleLinear, scaleTime } from '@visx/scale';
import { bisector } from 'd3-array';

/** About `count` round ticks covering `lo`..`hi` ("nice ticks", ADR-0023). */
export function niceTicks(lo: number, hi: number, count = 4): number[] {
  const span = hi - lo || 1;
  if (hi <= lo) hi = lo + span;
  const raw = span / count;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const e = raw / mag;
  const step = (e >= 7.5 ? 10 : e >= 3.5 ? 5 : e >= 1.5 ? 2 : 1) * mag;
  const out: number[] = [];
  for (let v = Math.floor(lo / step) * step; v <= Math.ceil(hi / step) * step + step / 2; v += step)
    out.push(+v.toFixed(10));
  return out;
}

export interface YDomain {
  ticks: number[];
  lo: number;
  hi: number;
}

/**
 * The y domain of a line chart: ticks from `min` (default 0, or the data minimum when that is
 * negative) to the data maximum plus 4%, exactly as the mockup does. `max` replaces the data maximum.
 */
export function yDomain(
  values: readonly number[],
  opts: { min?: number | undefined; max?: number | undefined; count?: number | undefined } = {},
): YDomain {
  const finite = values.filter((v) => Number.isFinite(v));
  const dataMax = finite.length ? Math.max(...finite) : 1;
  const dataMin = finite.length ? Math.min(...finite) : 0;
  const lo = opts.min ?? Math.min(0, dataMin);
  const hiRaw = opts.max ?? (dataMax > 0 ? dataMax * 1.04 : Math.max(0, dataMax));
  const ticks = niceTicks(lo, hiRaw > lo ? hiRaw : lo + 1, opts.count ?? 4);
  return { ticks, lo: ticks[0] as number, hi: ticks[ticks.length - 1] as number };
}

export interface LinearScale {
  (value: number): number;
  invert: (pixel: number) => number;
}

export interface TimeScale {
  (value: Date): number;
  invert: (pixel: number) => Date;
}

/** A linear scale from a `[lo, hi]` domain to a pixel range. */
export function linearScale(domain: [number, number], range: [number, number]): LinearScale {
  return scaleLinear<number>({ domain, range });
}

/** A time scale from epoch-millisecond bounds to a pixel range; one point sits in the middle. */
export function timeScale(domain: [number, number], range: [number, number]): TimeScale {
  if (domain[0] === domain[1]) {
    const mid = (range[0] + range[1]) / 2;
    return scaleTime<number>({
      domain: [new Date(domain[0] - 1), new Date(domain[1] + 1)],
      range: [mid, mid],
    });
  }
  return scaleTime<number>({ domain: [new Date(domain[0]), new Date(domain[1])], range });
}

/** Index of the entry in the sorted `xs` nearest to `target`. */
export function nearestIndex(xs: readonly number[], target: number): number {
  if (xs.length === 0) return -1;
  const i = bisector((x: number) => x).center(xs, target);
  return Math.max(0, Math.min(xs.length - 1, i));
}

/**
 * Which x labels to draw: every `every`-th from the last backwards (as the mockup), with the first
 * label always anchored and the last never dropped. A label too close to the first is dropped.
 */
export function thinLabels(n: number, plotWidth: number, minGap = 70): number[] {
  if (n <= 0) return [];
  const every = Math.max(1, Math.ceil(n / Math.max(2, Math.floor(plotWidth / minGap))));
  const picked: number[] = [];
  for (let i = n - 1; i >= 0; i -= every) picked.push(i);
  if (picked[picked.length - 1] !== 0) {
    // Drop the picked index nearest to 0 when it is closer than 0.75 steps, then anchor 0.
    const nearest = picked[picked.length - 1] as number;
    if (nearest < every * 0.75 && picked.length > 1) picked.pop();
    picked.push(0);
  }
  return picked.reverse();
}
