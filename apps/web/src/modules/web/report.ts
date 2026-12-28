import type { Overview } from '@wrapt/api-client/platform';
import type { WebSearch } from './search-params';

/*
 * The words and numbers of the Overview (DT5b B5, B6): the request a URL state makes, the
 * mockup's number formats, the tile deltas, the filter chips and the CSV files. Pure and
 * unit-tested.
 */

export type { Overview };

/** What decides the Overview request: the range, the comparison and the filters. */
export interface ReportState {
  range: 7 | 30 | 90 | 'custom';
  from?: string;
  to?: string;
  compare: 'previous' | 'none';
  filters: string[];
}

/** The Overview state of a URL; a custom range without both days falls back to 30 days. */
export function reportState(search: WebSearch): ReportState {
  const custom = search.range === 'custom' && search.from && search.to;
  return {
    range: custom ? 'custom' : search.range === 'custom' ? 30 : (search.range ?? 30),
    ...(custom ? { from: search.from, to: search.to } : {}),
    compare: search.compare ?? 'previous',
    filters: search.filter ?? [],
  } as ReportState;
}

/** The URL patch of a state: defaults are left out so links stay short. */
export function searchOf(state: ReportState): Partial<WebSearch> {
  return {
    range: state.range === 30 ? undefined : state.range,
    from: state.range === 'custom' ? state.from : undefined,
    to: state.range === 'custom' ? state.to : undefined,
    compare: state.compare === 'none' ? 'none' : undefined,
    filter: state.filters.length > 0 ? state.filters : undefined,
  };
}

/** The query of `GET .../overview`. `filter` repeats, one item per filter. */
export function overviewQuery(state: ReportState): Record<string, string | string[] | undefined> {
  return {
    ...(state.range === 'custom'
      ? { from: state.from, to: state.to }
      : { range: `${String(state.range)}d` }),
    compare: state.compare === 'none' ? 'none' : undefined,
    filter: state.filters.length > 0 ? state.filters : undefined,
  };
}

/** What a saved view stores (the `layout` of a `web_overview` view). */
export function layoutOf(state: ReportState): Record<string, unknown> {
  return {
    range: state.range,
    ...(state.range === 'custom' ? { from: state.from, to: state.to } : {}),
    compare: state.compare,
    filter: state.filters,
  };
}

/** The URL patch a saved view restores; unknown or malformed members fall back to the defaults. */
export function searchOfLayout(layout: Record<string, unknown>): Partial<WebSearch> {
  const range = layout['range'];
  const day = /^\d{4}-\d{2}-\d{2}$/;
  const from = layout['from'];
  const to = layout['to'];
  const filter = layout['filter'];
  const custom =
    range === 'custom' &&
    typeof from === 'string' &&
    typeof to === 'string' &&
    day.test(from) &&
    day.test(to);
  return searchOf({
    range: custom ? 'custom' : range === 7 || range === 90 ? range : 30,
    ...(custom ? { from, to } : {}),
    compare: layout['compare'] === 'none' ? 'none' : 'previous',
    filters: Array.isArray(filter)
      ? filter.filter((f): f is string => typeof f === 'string').slice(0, 10)
      : [],
  });
}

// ---- number formats of the mockup (`fmtN`, `pct`, `signed`, `fmtDate`) ----------------------

const nf0 = new Intl.NumberFormat('en-US');
export const fmtN = (n: number): string => nf0.format(Math.round(n));
export const pct = (v: number, digits = 1): string => `${(v * 100).toFixed(digits)}%`;
export const signed = (v: number, digits = 1): string =>
  `${v >= 0 ? '+' : '−'}${Math.abs(v * 100).toFixed(digits)}%`;
/** A share as a short percentage: `34%`, `31.2%`. */
export const sharePct = (share: number): string => `${String(+(share * 100).toFixed(1))}%`;

const MON = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
const DOW = ['Sun', 'Mon', 'Tue', 'Wed', 'Thu', 'Fri', 'Sat'];
const utc = (iso: string): Date => new Date(`${iso.slice(0, 10)}T00:00:00Z`);
/** `Oct 6`. */
export const fmtDate = (iso: string): string =>
  `${MON[utc(iso).getUTCMonth()] ?? ''} ${String(utc(iso).getUTCDate())}`;
/** `Mon, Oct 6`. */
export const fmtDateFull = (iso: string): string =>
  `${DOW[utc(iso).getUTCDay()] ?? ''}, ${fmtDate(iso)}`;
/** `Oct 6` for an axis, with the year when the range crosses one. */
export const todayIso = (): string => new Date().toISOString().slice(0, 10);

// ---- tiles ----------------------------------------------------------------------------------

export type Tone = 'good' | 'bad' | 'muted';
export interface Delta {
  text: string;
  tone: Tone;
}

/** The previous period's name: `previous 30 days`, or `previous period` for a custom range. */
export const previousLabel = (state: ReportState, days: number): string =>
  state.range === 'custom' ? 'previous period' : `previous ${String(days)} days`;

/** The mockup's `dl()`: the change against the previous value, or why there is none. */
export function countDelta(
  value: number,
  previous: number | null | undefined,
  label: string,
): Delta {
  if (!previous) return { text: 'No earlier data in range', tone: 'muted' };
  return {
    text: `${signed(value / previous - 1)} vs ${label}`,
    tone: value >= previous ? 'good' : 'bad',
  };
}

/** The signup rate's delta in percentage points; a dash without both values. */
export function rateDelta(
  value: number | null | undefined,
  previous: number | null | undefined,
  label: string,
): Delta {
  if (value == null || previous == null) return { text: '–', tone: 'muted' };
  return {
    text: `${((value - previous) * 100).toFixed(2)} pp vs ${label}`,
    tone: value >= previous ? 'good' : 'bad',
  };
}

const CONSENT_WORDS: Record<string, string> = {
  granted: 'granted',
  exempt: 'exempt',
  not_required: 'not required',
  unknown: 'unknown',
};

/** `Consent: 61% granted · 24% exempt · Bots excluded: 4.2%`, or `undefined` without data. */
export function consentLine(o: Pick<Overview, 'consent_mix' | 'bot_share'>): string | undefined {
  const parts: string[] = [];
  if (o.consent_mix.length > 0)
    parts.push(
      `Consent: ${o.consent_mix.map((c) => `${sharePct(c.share)} ${CONSENT_WORDS[c.state] ?? c.state}`).join(' · ')}`,
    );
  if (o.bot_share != null) parts.push(`Bots excluded: ${pct(o.bot_share)}`);
  return parts.length > 0 ? parts.join(' · ') : undefined;
}

// ---- panels ---------------------------------------------------------------------------------

/** A country's name from its ISO code; `(none)` is "Unknown". */
export function countryName(code: string): string {
  if (code === '(none)' || code === '') return 'Unknown';
  try {
    return new Intl.DisplayNames(['en'], { type: 'region' }).of(code.toUpperCase()) ?? code;
  } catch {
    return code;
  }
}

/** Codes for a visitor whose country nobody could tell. */
const UNKNOWN: ReadonlySet<string> = new Set(['', '(none)', 'ZZ', 'XX', 'T1']);

export const isCountry = (code: string): boolean => !UNKNOWN.has(code);

/** The country of one visit, inside a sentence. */
export const visitCountry = (code: string): string =>
  isCountry(code) ? countryName(code) : 'country unknown';

// ---- filters --------------------------------------------------------------------------------

export const FILTER_FIELDS = [
  { value: 'country', label: 'Country' },
  { value: 'device_type', label: 'Device type' },
  { value: 'browser', label: 'Browser' },
  { value: 'os', label: 'OS' },
  { value: 'referrer_domain', label: 'Referrer domain' },
  { value: 'utm_source', label: 'UTM source' },
  { value: 'utm_medium', label: 'UTM medium' },
  { value: 'utm_campaign', label: 'UTM campaign' },
] as const;

export const FILTER_OPS = [
  { value: 'eq', label: 'is' },
  { value: 'neq', label: 'is not' },
  { value: 'in', label: 'is one of' },
  { value: 'not_in', label: 'is none of' },
  { value: 'contains', label: 'contains' },
  { value: 'not_contains', label: 'does not contain' },
  { value: 'starts_with', label: 'starts with' },
] as const;

export const MAX_FILTERS = 10;

export interface ParsedFilter {
  field: string;
  op: string;
  value: string;
}

export function parseFilter(item: string): ParsedFilter {
  const [field = '', op = 'eq', ...rest] = item.split(':');
  return { field, op, value: rest.join(':') };
}

/** `country is DE`: a filter in words (the chip and the CSV header read it). */
export function filterWords(item: string): string {
  const f = parseFilter(item);
  const op = FILTER_OPS.find((o) => o.value === f.op)?.label ?? f.op;
  return `${f.field} ${op} ${f.value}`;
}

// ---- CSV ------------------------------------------------------------------------------------

const csvField = (v: string): string => (/[",\r\n]/.test(v) ? `"${v.replace(/"/g, '""')}"` : v);

/** A CSV file: an optional `# Filters:` comment row, the header and the rows, CRLF-separated. */
export function toCsv(header: string[], rows: string[][], filters: readonly string[]): string {
  const lines = [
    ...(filters.length > 0 ? [`# Filters: ${filters.join('; ')}`] : []),
    header.map(csvField).join(','),
    ...rows.map((r) => r.map(csvField).join(',')),
  ];
  return `${lines.join('\r\n')}\r\n`;
}

/** `top-pages-acme-site-country-eq-DE.csv`: the table, the property and the filters. */
export function csvName(table: string, property: string, filters: readonly string[]): string {
  const slug = (s: string): string => s.replace(/[^A-Za-z0-9]+/g, '-').replace(/^-|-$/g, '');
  return `${[table, property, ...filters.map(slug)].join('-')}.csv`;
}
