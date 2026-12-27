import type { RevenueStatus } from './types';
import { ALL_SOURCES } from './types';

/** Data older than this, or failing checks, turns the badge yellow (D21, PRD-09 section 6). */
export const STALE_AFTER_MS = 60 * 60 * 1000;

export type ChecksTone = 'ok' | 'warn';

export interface ChecksBadge {
  tone: ChecksTone;
  label: string;
}

/**
 * The checks badge of the header: yellow when the checks fail or the published build's data is
 * older than 60 minutes (or there is none), green otherwise.
 */
export function checksBadge(
  status: Pick<RevenueStatus, 'checks_failing_since' | 'data_through'>,
  now: number,
): ChecksBadge {
  if (status.checks_failing_since) return { tone: 'warn', label: 'Checks failing' };
  const through = status.data_through ? Date.parse(status.data_through) : Number.NaN;
  if (Number.isNaN(through)) return { tone: 'warn', label: 'No data yet' };
  if (now - through > STALE_AFTER_MS) return { tone: 'warn', label: 'Data is stale' };
  return { tone: 'ok', label: 'Checks passing' };
}

/** `13:30`, the viewer's local time, for "refreshed 13:30". */
export function refreshedAt(dataThrough: string | null | undefined): string | null {
  if (!dataThrough) return null;
  const at = new Date(dataThrough);
  if (Number.isNaN(at.getTime())) return null;
  return at.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit', hour12: false });
}

/** The header's sub line (mockup `vRevenue`): "Stripe · replaces ChartMogul · refreshed 13:30". */
export function subtitle(dataThrough: string | null | undefined): string {
  const at = refreshedAt(dataThrough);
  return `Stripe · replaces ChartMogul${at ? ` · refreshed ${at}` : ''}`;
}

/**
 * Whether "All sources" is a valid view: the report adds amounts, so it needs one currency
 * (REV-FR-20; the server answers `CurrenciesDiffer` otherwise).
 */
export function sourcesCombine(sources: readonly { currency: string }[]): boolean {
  return new Set(sources.map((s) => s.currency.toLowerCase())).size <= 1;
}

/**
 * The source the page reads: the `?source=` key when it is one of the sources, else the only
 * source, else `all` (when `allowAll`; with mixed currencies the first source).
 */
export function effectiveSource(
  requested: string | undefined,
  keys: readonly string[],
  allowAll = true,
): string {
  if (requested === ALL_SOURCES && keys.length > 1 && allowAll) return ALL_SOURCES;
  if (requested && keys.includes(requested)) return requested;
  if (keys.length === 1 || !allowAll) return keys[0] ?? ALL_SOURCES;
  return ALL_SOURCES;
}

/** The next source for `s`: `all` (when allowed) and then each key in turn, wrapping around. */
export function nextSource(current: string, keys: readonly string[], allowAll = true): string {
  const ring = allowAll ? [ALL_SOURCES, ...keys] : [...keys];
  return ring[(ring.indexOf(current) + 1) % ring.length] ?? ALL_SOURCES;
}

/*
 * Money and dates the Overview and MRR movements screens print (mockup `fmtN`, `money`,
 * `moneySigned`, `moneyAxis`, `pct`, `signed`). The API sends cents; the screens show whole
 * dollars, as the mockup does.
 */

const integer = new Intl.NumberFormat('en-US', { maximumFractionDigits: 0 });
const MINUS = '−';

/** The mockup's `$`; other currencies print their symbol or code. */
export function currencySymbol(currency: string): string {
  switch (currency.toLowerCase()) {
    case 'usd':
      return '$';
    case 'eur':
      return '€';
    case 'gbp':
      return '£';
    default:
      return `${currency.toUpperCase()} `;
  }
}

const dollars = (cents: number): number => Math.round(cents / 100);

/** `$52,380`. */
export function moneyFull(cents: number, currency = 'usd'): string {
  return `${currencySymbol(currency)}${integer.format(dollars(cents))}`;
}

/** The mockup's `money`: `$9,800`, `$12k`, `$628.6k`. */
export function moneyCompact(cents: number, currency = 'usd'): string {
  const d = cents / 100;
  const body = d >= 10000 ? `${(d / 1000).toFixed(1).replace(/\.0$/, '')}k` : integer.format(d);
  return `${currencySymbol(currency)}${body}`;
}

/** `$56.87`: cents kept, for per-seat figures. */
export const moneyPrecise = (cents: number, currency = 'usd'): string =>
  `${currencySymbol(currency)}${(cents / 100).toFixed(2)}`;

/** `+$1,000`, `−$540`, `$0`. */
export function moneySigned(cents: number, currency = 'usd'): string {
  const d = dollars(cents);
  const sign = d > 0 ? '+' : d < 0 ? MINUS : '';
  return `${sign}${currencySymbol(currency)}${integer.format(Math.abs(d))}`;
}

/** The y-axis of the money charts: `$50K`, `−$1.8K`. */
export function moneyAxis(cents: number, currency = 'usd'): string {
  const d = Math.abs(cents / 100);
  const body =
    d >= 1000
      ? `${(d / 1000).toFixed(d >= 10000 ? 0 : 1).replace(/\.0$/, '')}K`
      : String(+d.toFixed(2));
  return `${cents < 0 ? MINUS : ''}${currencySymbol(currency)}${body}`;
}

/** `4.2%` for basis points. */
export const pctBp = (bp: number): string => `${(bp / 100).toFixed(1)}%`;

/** `+13.9%` / `−2.5%` for basis points. */
export const signedPctBp = (bp: number): string =>
  `${bp >= 0 ? '+' : MINUS}${(Math.abs(bp) / 100).toFixed(1)}%`;

const utc = (iso: string): Date => new Date(`${iso.slice(0, 10)}T00:00:00Z`);
const monthPart = (iso: string, month: 'short' | 'long'): string =>
  utc(iso).toLocaleDateString('en-US', { month, timeZone: 'UTC' });

/** `Oct`. */
export const monthShort = (iso: string): string => monthPart(iso, 'short');
/** `October`. */
export const monthLong = (iso: string): string => monthPart(iso, 'long');
/** `October 2026`. */
export const monthFull = (iso: string): string =>
  utc(iso).toLocaleDateString('en-US', { month: 'long', year: 'numeric', timeZone: 'UTC' });
/** The month before the one `iso` is in: `September`. */
export function previousMonthLong(iso: string): string {
  const day = utc(iso);
  day.setUTCDate(0);
  return monthLong(day.toISOString());
}

/** `Mon, Oct 19` style day for the movements tables (mockup `fmtDay`, without "Today"). */
export function dayLabel(iso: string): string {
  return utc(iso).toLocaleDateString('en-US', { month: 'short', day: 'numeric', timeZone: 'UTC' });
}

/** The mockup's billing column words. */
export function billingLabel(interval: string | null | undefined): string {
  switch (interval) {
    case 'month':
      return 'Monthly';
    case 'quarter':
      return 'Quarterly';
    case 'year':
      return 'Annual';
    default:
      return '–';
  }
}

/** `Oct 2026`. */
export const monthYearShort = (iso: string): string =>
  utc(iso).toLocaleDateString('en-US', { month: 'short', year: 'numeric', timeZone: 'UTC' });

/** A unit price: `$50`, or `$12.50` when it has cents. */
export const moneyUnit = (cents: number, currency = 'usd'): string =>
  cents % 100 === 0 ? moneyFull(cents, currency) : moneyPrecise(cents, currency);

/** A number of seats or customers, one decimal at most: `38`, `37.5`. */
export const countAvg = (n: number): string =>
  new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 }).format(n);

/** A saved segment's filters in words: `Plan Team · Annual`, `Unmapped`; empty means everyone. */
export function filterWords(
  filter: {
    source?: string | null | undefined;
    plan?: string | null | undefined;
    interval?: string | null | undefined;
    seats_min?: number | null | undefined;
    seats_max?: number | null | undefined;
    mrr_min?: number | null | undefined;
    mrr_max?: number | null | undefined;
    cohort?: string | null | undefined;
    mapped?: boolean | null | undefined;
  },
  currency = 'usd',
): string {
  const range = (
    label: string,
    min: number | null | undefined,
    max: number | null | undefined,
    fmt: (n: number) => string,
  ) => {
    if (min != null && max != null) return `${label} ${fmt(min)}–${fmt(max)}`;
    if (min != null) return `${label} ≥ ${fmt(min)}`;
    if (max != null) return `${label} ≤ ${fmt(max)}`;
    return null;
  };
  const parts = [
    filter.source ? `Source ${filter.source}` : null,
    filter.plan ? `Plan ${filter.plan}` : null,
    filter.interval ? billingLabel(filter.interval) : null,
    range('Seats', filter.seats_min, filter.seats_max, String),
    range('MRR', filter.mrr_min, filter.mrr_max, (n) => moneyFull(n, currency)),
    filter.cohort ? `Cohort ${monthFull(filter.cohort)}` : null,
    filter.mapped == null ? null : filter.mapped ? 'Mapped' : 'Unmapped',
  ].filter((p): p is string => p !== null);
  return parts.length === 0 ? 'Every customer' : parts.join(' · ');
}

/** How long ago, coarse: `just now`, `12 min ago`, `3 h ago`, `5 d ago`; `never` without a time. */
export function relativeTime(iso: string | null | undefined, now = Date.now()): string {
  if (!iso) return 'never';
  const at = Date.parse(iso);
  if (Number.isNaN(at)) return 'never';
  const minutes = Math.floor(Math.max(0, now - at) / 60_000);
  if (minutes < 1) return 'just now';
  if (minutes < 60) return `${String(minutes)} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 48) return `${String(hours)} h ago`;
  return `${String(Math.floor(hours / 24))} d ago`;
}

/** `2026-10-01` to the API's start-of-day timestamp, `2026-10-01T00:00:00Z`. */
export const dayStart = (day: string): string => `${day}T00:00:00Z`;
/** `2026-10-01` to the API's end-of-day timestamp. */
export const dayEnd = (day: string): string => `${day}T23:59:59Z`;
