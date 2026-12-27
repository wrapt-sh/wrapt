import { formatDay, formatNumber, resolveFormat, toTime } from './format';
import type { DateOptions, Grain, ValueFormat, XValue } from './format';

export type { Grain };

const GRAIN_WORD: Record<Grain, string> = {
  hour: 'hourly',
  day: 'daily',
  week: 'weekly',
  month: 'monthly',
};

export interface SummaryPoint {
  /** An ISO day, `2026-10-08`, or any other chart x value. */
  x: XValue;
  y: number | null;
}

export interface SummarySeries {
  label: string;
  points: readonly SummaryPoint[];
}

/**
 * The figure's text summary for one or more series (ADR-0023): `Visitors, Sep 21 – Oct 19, daily:
 * min 902, max 4,480 (Oct 8), last 2,316.` The range runs from the first to the last point; nulls
 * are skipped for min, max and last; a series with no value says so. With several series each gets
 * its own clause under the shared `title`, joined with semicolons; the years show when the range
 * crosses them.
 */
export function summarizeSeriesSet({
  title,
  series,
  grain = 'day',
  format = formatNumber,
  tz,
  formatX,
}: {
  title: string;
  series: readonly SummarySeries[];
  grain?: Grain | undefined;
  format?: ValueFormat | undefined;
  tz?: string | undefined;
  /** Replaces the default x label (`Oct 8`, `Oct 2026` for months) at the range edges and peak. */
  formatX?: ((x: string) => string) | undefined;
}): string {
  const fmt = resolveFormat(format);
  const times = series.flatMap((s) => s.points.map((p) => toTime(p.x)));
  const hasValue = series.some((s) => s.points.some((p) => p.y !== null));
  if (times.length === 0 || !hasValue) return `${title}: no data.`;
  const first = Math.min(...times);
  const end = Math.max(...times);
  const dateOpts: DateOptions = { grain: grain === 'hour' ? 'day' : grain, tz };
  const sameYear = new Date(first).getUTCFullYear() === new Date(end).getUTCFullYear();
  const label = (x: XValue): string =>
    formatX
      ? formatX(x instanceof Date ? x.toISOString().slice(0, 10) : x)
      : formatDay(x, dateOpts);
  const edge = (t: number): string =>
    formatX
      ? label(new Date(t))
      : sameYear
        ? formatDay(new Date(t), dateOpts)
        : new Intl.DateTimeFormat('en-US', {
            month: 'short',
            day: 'numeric',
            year: 'numeric',
            timeZone: tz ?? 'UTC',
          }).format(new Date(t));
  const clauses = series.map((s) => {
    const present = s.points.filter((p): p is { x: XValue; y: number } => p.y !== null);
    const last = present[present.length - 1];
    if (!last) return `${s.label}: no data`;
    let hi = last;
    let lo = last;
    for (const p of present) {
      if (p.y < lo.y) lo = p;
      if (p.y > hi.y) hi = p;
    }
    // The peak is the first point that reaches the maximum.
    const peak = present.find((p) => p.y === hi.y) ?? hi;
    const body = `min ${fmt(lo.y)}, max ${fmt(hi.y)} (${label(peak.x)}), last ${fmt(last.y)}`;
    return series.length > 1 ? `${s.label} ${body}` : body;
  });
  return `${title}, ${edge(first)} – ${edge(end)}, ${GRAIN_WORD[grain]}: ${clauses.join('; ')}.`;
}

/**
 * The summary of one series: `Visitors, Sep 21 – Oct 19, daily: min 902, max 4,480 (Oct 8), last
 * 2,316.` Nulls are skipped; a series with no value says so.
 */
export function summarizeSeries({
  label,
  points,
  grain,
  format,
  tz,
  formatX,
}: {
  label: string;
  points: readonly SummaryPoint[];
  grain: Grain;
  format?: ValueFormat | undefined;
  tz?: string | undefined;
  formatX?: ((x: string) => string) | undefined;
}): string {
  return summarizeSeriesSet({
    title: label,
    series: [{ label, points }],
    grain,
    format,
    tz,
    formatX,
  });
}
