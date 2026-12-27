import type { Overview } from '@wrapt/api-client/platform';

/*
 * The Overview of `GET /web/properties/{property}/overview` for `pnpm dev:mock` and the tests
 * (DT5b B5). Fictional numbers shaped like the mockup's `WEB`/`WEB_DAYS`: the same sources, pages
 * and countries, a daily series that grows with weekend dips and a spike on Oct 8. The request is
 * honoured roughly: the range (`7d|30d|90d` or `from`/`to`), `compare`, and filters (a country
 * filter narrows the Countries panel; every filter scales the numbers down). Validation follows
 * the backend: `channel`, `path` and `entry_path` answer `unsupported_filter`.
 */

export type OverviewProblem = [pointer: string, code: string, message: string];

const SOURCES: [string, number][] = [
  ['Google organic', 34],
  ['Direct', 22],
  ['Hacker News', 11],
  ['LinkedIn', 9],
  ['GitHub', 8],
  ['Newsletter', 6],
  ['X', 5],
  ['Other', 5],
];
const PAGES: [string, number, number][] = [
  ['/', 31.2, 38],
  ['/pricing', 14.8, 52],
  ['/docs/quickstart', 11.9, 24],
  ['/blog/why-reports-go-stale', 8.4, 61],
  ['/pilot', 4.6, 41],
  ['/webinar/reports', 2.1, 45],
  ['/security', 1.9, 33],
];
const COUNTRIES: [string, number][] = [
  ['US', 38],
  ['DE', 11],
  ['GB', 9],
  ['IN', 7],
  ['NL', 5],
  ['PL', 4],
  ['CA', 4],
  ['(none)', 22],
];
const FIELDS = [
  'country',
  'device_type',
  'browser',
  'os',
  'referrer_domain',
  'utm_source',
  'utm_medium',
  'utm_campaign',
];
const UNSUPPORTED = ['channel', 'path', 'entry_path'];
const OPS = [
  'eq',
  'neq',
  'in',
  'not_in',
  'contains',
  'not_contains',
  'starts_with',
  'is_set',
  'is_not_set',
];
/** The first day the mock has data for; earlier ranges have no previous period to compare. */
const FIRST_DAY = '2026-07-22';

const DAY = 86_400_000;
const day = (ms: number): string => new Date(ms).toISOString().slice(0, 10);
const ms = (iso: string): number => Date.parse(`${iso}T00:00:00Z`);

function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a += 0x6d2b79f5;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}
function hash(s: string): number {
  let h = 2166136261;
  for (let i = 0; i < s.length; i++) h = Math.imul(h ^ s.charCodeAt(i), 16777619);
  return h;
}

/** One day, as the mockup's `WEB_DAYS` builds it (`v` visitors, `su` signups, `ses` sessions). */
function dayStats(iso: string): { v: number; su: number; ses: number } {
  const dow = new Date(ms(iso)).getUTCDay();
  const index = Math.min(89, Math.max(0, Math.round((ms(iso) - ms(FIRST_DAY)) / DAY)));
  let v = 1650 + index * 7.5;
  if (dow === 0 || dow === 6) v *= 0.56;
  if (iso === '2026-10-08') v *= 2.7;
  if (iso === '2026-10-09') v *= 1.7;
  const r = rng(hash(iso));
  v *= 0.93 + r() * 0.14;
  const su = v * (0.016 + r() * 0.006) * (iso >= '2026-10-06' ? 1.08 : 1);
  return { v: Math.round(v), su: Math.round(su), ses: Math.round(v * (1.32 + r() * 0.08)) };
}

interface Filter {
  field: string;
  op: string;
  value: string;
}

function parseFilters(items: string[]): Filter[] | OverviewProblem[] {
  const problems: OverviewProblem[] = [];
  const out: Filter[] = [];
  if (items.length > 10) return [['/filter', 'too_many', 'at most 10 filters']];
  items.forEach((item, i) => {
    const [field = '', op, ...rest] = item.split(':');
    if (op === undefined) {
      problems.push([`/filter/${String(i)}`, 'invalid_filter', 'a filter is field:op:value']);
    } else if (UNSUPPORTED.includes(field)) {
      problems.push([
        `/filter/${String(i)}/field`,
        'unsupported_filter',
        `the query layer does not filter web reports by \`${field}\` yet; the report is not filtered silently`,
      ]);
    } else if (!FIELDS.includes(field)) {
      problems.push([
        `/filter/${String(i)}/field`,
        'unknown_filter_field',
        'filter by country, device_type, browser, os, referrer_domain, utm_source, utm_medium or utm_campaign',
      ]);
    } else if (!OPS.includes(op)) {
      problems.push([`/filter/${String(i)}/op`, 'invalid_op', 'an operator of the query layer']);
    } else {
      out.push({ field, op, value: rest.join(':') });
    }
  });
  return problems.length > 0 ? problems : out;
}

const isProblems = (value: Filter[] | OverviewProblem[]): value is OverviewProblem[] =>
  value.some((v) => Array.isArray(v));

/** The share of the traffic the filters keep: a country filter keeps that country's share. */
function keep(filters: Filter[]): number {
  let factor = 1;
  for (const f of filters) {
    if (f.field === 'country' && f.op === 'eq') {
      factor *= (COUNTRIES.find(([code]) => code === f.value)?.[1] ?? 3) / 100;
    } else if (f.op === 'neq' || f.op === 'not_in' || f.op === 'not_contains') factor *= 0.9;
    else factor *= 0.4;
  }
  return factor;
}

function totals(from: string, to: string, factor: number) {
  let v = 0;
  let ses = 0;
  let su = 0;
  for (let t = ms(from); t <= ms(to); t += DAY) {
    const d = dayStats(day(t));
    v += d.v;
    ses += d.ses;
    su += d.su;
  }
  return {
    v: Math.round(v * factor),
    ses: Math.round(ses * factor),
    su: Math.round(su * factor),
  };
}

/** The Overview for `url` (`?range=`, `from`/`to`, `compare`, repeated `filter`), or problems. */
export function buildOverview(
  url: URL,
  property: string,
  hasData: boolean,
): Overview | OverviewProblem[] {
  const q = url.searchParams;
  const today = day(Date.now());
  const from = q.get('from');
  const to = q.get('to');
  let start: string;
  let end: string;
  if (from !== null || to !== null) {
    if (from === null || to === null)
      return [['/from', 'invalid', 'a custom range needs both from and to']];
    if (from > to) return [['/from', 'invalid', 'from must be on or before to']];
    if (to > today) return [['/to', 'invalid', 'to must not be in the future']];
    start = from;
    end = to;
  } else {
    const range = q.get('range') ?? '30d';
    const days = range === '7d' ? 7 : range === '90d' ? 90 : 30;
    end = today;
    start = day(ms(today) - (days - 1) * DAY);
  }
  const filters = parseFilters(q.getAll('filter'));
  if (isProblems(filters)) return filters;
  const factor = keep(filters);
  const days = Math.round((ms(end) - ms(start)) / DAY) + 1;
  const compare =
    q.get('compare') === 'none'
      ? null
      : { from: day(ms(start) - days * DAY), to: day(ms(start) - DAY) };
  const now = totals(start, end, factor);
  const before =
    compare !== null && compare.from >= FIRST_DAY
      ? totals(compare.from, compare.to, factor)
      : { v: 0, ses: 0, su: 0 };
  const series: Overview['series'] = [];
  for (let t = ms(start); t <= ms(end); t += DAY) {
    const d = dayStats(day(t));
    series.push({
      day: day(t),
      visitors: Math.round(d.v * factor),
      signups: Math.round(d.su * factor),
    });
  }
  const country = filters.find((f) => f.field === 'country' && f.op === 'eq');
  return {
    property,
    has_data: hasData,
    range: { from: start, to: end, days },
    compare,
    filters: q.getAll('filter'),
    tiles: {
      visitors: { value: now.v, previous: compare === null ? null : before.v },
      sessions: { value: now.ses, previous: compare === null ? null : before.ses },
      signups: { value: now.su, previous: compare === null ? null : before.su },
      signup_rate: {
        value: now.v === 0 ? null : now.su / now.v,
        previous: compare === null || before.v === 0 ? null : before.su / before.v,
      },
      visitors_estimate: { estimate: false, cookieless_share: null },
    },
    series,
    channels: SOURCES.map(([value, p]) => ({
      value,
      visitors: Math.round((now.v * p) / 100),
      share: p / 100,
    })),
    pages: PAGES.map(([path, s, b]) => ({
      path,
      pageviews: Math.round((now.v * 2.1 * s) / 100),
      share: s / 100,
      bounce_rate: b / 100,
    })),
    countries: country
      ? [{ value: country.value, visitors: now.v, share: 1 }]
      : COUNTRIES.map(([value, p]) => ({
          value,
          visitors: Math.round((now.v * p) / 100),
          share: p / 100,
        })),
    consent_mix: [
      { state: 'granted', sessions: Math.round(now.ses * 0.61), share: 0.61 },
      { state: 'exempt', sessions: Math.round(now.ses * 0.24), share: 0.24 },
      { state: 'not_required', sessions: Math.round(now.ses * 0.1), share: 0.1 },
      { state: 'unknown', sessions: Math.round(now.ses * 0.05), share: 0.05 },
    ],
    bot_share: 0.042,
    freshness: new Date().toISOString(),
  };
}
