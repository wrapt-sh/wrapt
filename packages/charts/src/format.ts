export type Grain = 'hour' | 'day' | 'week' | 'month';

const MINUS = '−';

function signText(text: string, negative: boolean): string {
  return negative ? MINUS + text : text;
}

/** `4,480`; `digits` decimals, none by default. Negatives use a true minus sign. */
export function formatNumber(n: number, digits = 0): string {
  const body = new Intl.NumberFormat('en-US', {
    minimumFractionDigits: digits,
    maximumFractionDigits: digits,
  }).format(Math.abs(n));
  return signText(body, n < 0 && Number(body.replace(/,/g, '')) !== 0);
}

/** `900`, `1.5K`, `12K`: axis labels. Negatives use a true minus sign. */
export function formatCompact(n: number): string {
  const abs = Math.abs(n);
  const body =
    abs >= 1000
      ? (abs / 1000).toFixed(abs >= 10_000 ? 0 : 1).replace(/\.0$/, '') + 'K'
      : String(+abs.toFixed(2));
  return signText(body, n < 0 && body !== '0');
}

/** A ratio as a percent: `0.336` is `33.6%`. */
export function percent(ratio: number, digits = 1): string {
  const body = (Math.abs(ratio) * 100).toFixed(digits);
  return signText(`${body}%`, ratio < 0 && Number(body) !== 0);
}

/** A ratio change with an explicit sign: `+12.8%`, `−3.0%`. */
export function signedPercent(ratio: number, digits = 1): string {
  const body = (Math.abs(ratio) * 100).toFixed(digits);
  return (ratio < 0 && Number(body) !== 0 ? MINUS : '+') + `${body}%`;
}

/** A difference of two ratios in percentage points: `0.055` is `+5.5 pp`. */
export function pp(deltaRatio: number, digits = 1): string {
  const body = (Math.abs(deltaRatio) * 100).toFixed(digits);
  return (deltaRatio < 0 && Number(body) !== 0 ? MINUS : '+') + `${body} pp`;
}

export type NamedFormat = 'compact' | 'number' | 'percent' | 'signedPercent' | 'pp';
export type ValueFormat = NamedFormat | ((value: number) => string);

const NAMED: Record<NamedFormat, (v: number) => string> = {
  compact: formatCompact,
  number: (v) => formatNumber(v),
  percent: (v) => percent(v),
  signedPercent: (v) => signedPercent(v),
  pp: (v) => pp(v),
};

/** A named format or a function, as a function; `compact` when none is given. */
export function resolveFormat(format: ValueFormat | undefined): (value: number) => string {
  if (typeof format === 'function') return format;
  return NAMED[format ?? 'compact'];
}

// ---------------------------------------------------------------- dates

/** A chart x value: a `Date`, an ISO date (`2026-10-08`) or an ISO date-time. */
export type XValue = Date | string;

const DATE_ONLY = /^\d{4}-\d{2}-\d{2}$/;

/** Epoch milliseconds of an x value; a date-only string is midnight UTC. */
export function toTime(x: XValue): number {
  if (x instanceof Date) return x.getTime();
  return DATE_ONLY.test(x) ? Date.parse(`${x}T00:00:00Z`) : Date.parse(x);
}

export interface DateOptions {
  grain?: Grain | undefined;
  /** IANA time zone for instants; calendar dates (date-only strings) always render in UTC. */
  tz?: string | undefined;
  /** `formatDayFull` of a day: add the year (`Thu, Oct 8, 2026`). Off by default (`Thu, Oct 8`). */
  year?: boolean | undefined;
}

function zoneFor(x: XValue, tz: string | undefined): string {
  if (typeof x === 'string' && DATE_ONLY.test(x)) return 'UTC';
  return tz ?? 'UTC';
}

/**
 * The short axis label: `Oct 8` for an ISO day (UTC, so the label never slips a day),
 * `Oct 8, 13:00` for hours, `Oct 2026` for months.
 */
export function formatDay(x: XValue, { grain = 'day', tz }: DateOptions = {}): string {
  const timeZone = zoneFor(x, tz);
  const d = new Date(toTime(x));
  if (grain === 'month') {
    return new Intl.DateTimeFormat('en-US', { month: 'short', year: 'numeric', timeZone }).format(
      d,
    );
  }
  if (grain === 'hour') {
    return new Intl.DateTimeFormat('en-US', {
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
      timeZone,
    }).format(d);
  }
  return new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric', timeZone }).format(d);
}

/** The tooltip and table label: `Tue, Oct 6`, `Week of Oct 5`, `Oct 2026`. */
export function formatDayFull(
  x: XValue,
  { grain = 'day', tz, year = false }: DateOptions = {},
): string {
  const timeZone = zoneFor(x, tz);
  const d = new Date(toTime(x));
  if (grain === 'week') return `Week of ${formatDay(x, { grain: 'day', tz })}`;
  if (grain === 'month') return formatDay(x, { grain, tz });
  if (grain === 'hour') {
    return new Intl.DateTimeFormat('en-US', {
      weekday: 'short',
      month: 'short',
      day: 'numeric',
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
      timeZone,
    }).format(d);
  }
  return new Intl.DateTimeFormat('en-US', {
    weekday: 'short',
    month: 'short',
    day: 'numeric',
    ...(year ? { year: 'numeric' as const } : {}),
    timeZone,
  }).format(d);
}
