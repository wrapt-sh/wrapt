import type {
  BreakdownQuery,
  CreateMetric,
  Grain,
  MetricSpec,
  SeriesDef,
  TrendQuery,
} from './types';

/*
 * The pure rules of the Explore tab (DT6b I5a, PA-FR-29): the series the builder holds, the C3
 * query they make, the formula check, the metric draft a trend can become, and the CSV of a
 * result table. The series ids are C3's `A` to `F`, so a formula reads them by letter.
 */

export const MAX_SERIES = 6;
export const SERIES_IDS = ['A', 'B', 'C', 'D', 'E', 'F'] as const;

export type MeasureChoice = 'count' | 'unique_user' | 'unique_account' | 'sum' | 'mean';

export const MEASURES: { value: MeasureChoice; label: string }[] = [
  { value: 'count', label: 'Count of events' },
  { value: 'unique_user', label: 'Unique users' },
  { value: 'unique_account', label: 'Unique workspaces' },
  { value: 'sum', label: 'Sum of a property' },
  { value: 'mean', label: 'Mean of a property' },
];

/** One row of the series builder. */
export interface SeriesRow {
  id: string;
  event: string;
  measure: MeasureChoice;
  /** The numeric property of `sum` and `mean`. */
  property: string;
}

export const needsProperty = (m: MeasureChoice): boolean => m === 'sum' || m === 'mean';

/** The first id (`A` to `F`) no row uses. */
export function nextId(rows: readonly SeriesRow[]): string | undefined {
  const used = new Set(rows.map((r) => r.id));
  return SERIES_IDS.find((id) => !used.has(id));
}

export const newRow = (rows: readonly SeriesRow[], event: string): SeriesRow | undefined => {
  const id = nextId(rows);
  return id === undefined ? undefined : { id, event, measure: 'count', property: '' };
};

/** Whether a row can be queried: an event, and a property where its measure wants one. */
export const rowReady = (r: SeriesRow): boolean =>
  r.event !== '' && (!needsProperty(r.measure) || r.property.trim() !== '');

/** The C3 series definition of a row. */
export function seriesDef(r: SeriesRow): SeriesDef {
  const measure: SeriesDef['measure'] =
    r.measure === 'unique_user'
      ? { type: 'unique', unit: 'user' }
      : r.measure === 'unique_account'
        ? { type: 'unique', unit: 'account' }
        : needsProperty(r.measure)
          ? { type: r.measure === 'sum' ? 'sum' : 'mean', property: r.property.trim() }
          : { type: 'count' };
  return { id: r.id, event: r.event, measure };
}

const TOKEN = /\s*([A-F]|\d+(?:\.\d+)?|[()+\-*/])\s*/y;

/**
 * Checks a formula the way C3 reads it (ids `A` to `F`, numbers, `+ - * /` and parentheses):
 * returns a sentence when it is wrong, `undefined` when it is fine or empty. Only ids of existing
 * series are allowed.
 */
export function formulaProblem(formula: string, ids: readonly string[]): string | undefined {
  const text = formula.trim();
  if (text === '') return undefined;
  const tokens: string[] = [];
  TOKEN.lastIndex = 0;
  let at = 0;
  while (at < text.length) {
    TOKEN.lastIndex = at;
    const m = TOKEN.exec(text);
    if (!m?.[1]) return 'Use series letters, numbers, + - * / and parentheses.';
    tokens.push(m[1]);
    at = TOKEN.lastIndex;
  }
  let depth = 0;
  let expectOperand = true;
  for (const t of tokens) {
    if (t === '(') {
      if (!expectOperand) return 'Put an operator before the parenthesis.';
      depth += 1;
    } else if (t === ')') {
      if (expectOperand || depth === 0) return 'The parentheses do not match.';
      depth -= 1;
    } else if ('+-*/'.includes(t) && t.length === 1) {
      if (expectOperand) return 'An operator needs a value before it.';
      expectOperand = true;
    } else {
      if (!expectOperand) return 'Put an operator between the values.';
      if (/^[A-F]$/.test(t) && !ids.includes(t)) return `There is no series ${t}.`;
      expectOperand = false;
    }
  }
  if (expectOperand) return 'The formula ends with an operator.';
  return depth === 0 ? undefined : 'The parentheses do not match.';
}

export interface ExploreState {
  rows: readonly SeriesRow[];
  formula: string;
  grain: Grain;
  weeks: number;
  compare: boolean;
  namespace: string | undefined;
  /** The breakdown fields (`split`): at most two; the trend splits by the first. */
  split: string | undefined;
}

const base = (s: ExploreState) => ({
  range: { last: `${String(s.weeks)}w` },
  ...(s.namespace ? { namespace: s.namespace } : {}),
});

/** The trend the builder describes: every ready row, the formula, an optional split and comparison. */
export function trendQuery(s: ExploreState): TrendQuery & { kind: 'trend' } {
  const rows = s.rows.filter(rowReady);
  const formula = s.formula.trim();
  return {
    kind: 'trend',
    ...base(s),
    grain: s.grain,
    series: rows.map(seriesDef),
    ...(formula === '' ? {} : { formula }),
    ...(s.split ? { breakdown: [s.split] } : {}),
    ...(s.compare ? { compare: 'previous_period' as const } : {}),
  };
}

/** The breakdown of the first row's measure by the split field (the default is the event name). */
export function breakdownQuery(
  s: ExploreState,
): (BreakdownQuery & { kind: 'breakdown' }) | undefined {
  const first = s.rows.find(rowReady);
  if (!first) return undefined;
  const { id, event, measure } = seriesDef(first);
  return {
    kind: 'breakdown',
    ...base(s),
    fields: [s.split ?? 'event'],
    measure: { id, event, measure },
  };
}

/** The slug a name makes: lower-case, `_`, a letter first. */
export function slugOf(name: string): string {
  const slug = name
    .toLowerCase()
    .replaceAll(/[^a-z0-9]+/g, '_')
    .replaceAll(/^_+|_+$/g, '')
    .slice(0, 64);
  return /^[a-z]/.test(slug) ? slug : `m_${slug}`;
}

const TYPE: Record<MeasureChoice, MetricSpec['type']> = {
  count: 'count',
  unique_user: 'unique',
  unique_account: 'unique',
  sum: 'sum',
  mean: 'mean',
};

const measureOf = (r: SeriesRow) => {
  const def = seriesDef(r);
  return {
    event: def.event,
    type: def.measure.type,
    ...(def.measure.property ? { property: def.measure.property } : {}),
  };
};

/** The rows of series A and B, by id (the order of the rows is not the order of the formula). */
const operands = (rows: SeriesRow[]): [SeriesRow, SeriesRow] | undefined => {
  const a = rows.find((r) => r.id === 'A');
  const b = rows.find((r) => r.id === 'B');
  return a && b ? [a, b] : undefined;
};

/**
 * Why the trend cannot become a metric draft, or `undefined`: a draft is one series, or the formula
 * `A / B` (a ratio). Anything else has no C3 metric type yet.
 */
export function draftProblem(s: ExploreState): string | undefined {
  const rows = s.rows.filter(rowReady);
  const formula = s.formula.replaceAll(/\s+/g, '');
  if (rows.length === 0) return 'Add a series first.';
  if (formula === '' && rows.length === 1) return undefined;
  if (formula === 'A/B' && rows.length === 2 && operands(rows)) return undefined;
  return 'A metric draft is one series, or the formula A / B.';
}

/** The `POST /analytics/catalog/metrics` body for a draft (see `draftProblem`). */
export function metricDraft(
  s: ExploreState,
  name: string,
  unit: NonNullable<MetricSpec['unit']>,
): CreateMetric | undefined {
  if (draftProblem(s) !== undefined || !s.namespace) return undefined;
  const rows = s.rows.filter(rowReady);
  const pair = rows.length === 2 ? operands(rows) : undefined;
  const [a, b] = pair ?? [rows[0], undefined];
  if (!a) return undefined;
  const common = {
    name: name.trim(),
    namespace: s.namespace,
    slug: slugOf(name),
    source: 'product' as const,
    unit,
    grain: s.grain,
  };
  if (b)
    return {
      spec: { ...common, type: 'ratio', numerator: measureOf(a), denominator: measureOf(b) },
    };
  const own = measureOf(a);
  return {
    spec: {
      ...common,
      type: TYPE[a.measure],
      event: a.event,
      ...(own.property ? { property: own.property } : {}),
    },
  };
}

// The CSV helpers live in `csv.ts`; they stay importable from here.
export { csvName, toCsv } from './csv';

// ---- the URL and saved insights --------------------------------------------------------------

const MEASURE_CHOICES = new Set<string>(MEASURES.map((m) => m.value));

/** A series row as one URL value: `A|repo_connected|count|` (id, event, measure, property). */
export const encodeRow = (r: SeriesRow): string => [r.id, r.event, r.measure, r.property].join('|');

/** The row a URL value stands for; `undefined` when it is not one. */
export function decodeRow(text: string): SeriesRow | undefined {
  const [id, event, measure, property = '', ...rest] = text.split('|');
  if (rest.length > 0 || id === undefined || event === undefined || measure === undefined)
    return undefined;
  if (!(SERIES_IDS as readonly string[]).includes(id) || event === '') return undefined;
  if (!MEASURE_CHOICES.has(measure)) return undefined;
  return { id, event, measure: measure as MeasureChoice, property };
}

/** The rows of a URL's `series` values: the valid ones with an id once; `undefined` when none. */
export function decodeRows(values: readonly string[] | undefined): SeriesRow[] | undefined {
  const rows: SeriesRow[] = [];
  for (const v of values ?? []) {
    const row = decodeRow(v);
    if (row && !rows.some((r) => r.id === row.id)) rows.push(row);
  }
  return rows.length === 0 ? undefined : rows.slice(0, MAX_SERIES);
}

/** What opening a saved trend or breakdown sets in Explore. */
export interface ExploreFromQuery {
  mode: 'trend' | 'breakdown';
  rows: SeriesRow[];
  formula: string;
  grain: Grain;
  weeks: number;
  split: string | undefined;
}

const rowOf = (def: SeriesDef): SeriesRow => {
  const event = def.event;
  const m = def.measure;
  const measure: MeasureChoice =
    m.type === 'unique'
      ? m.unit === 'user'
        ? 'unique_user'
        : 'unique_account'
      : m.type === 'sum' || m.type === 'mean'
        ? m.type
        : 'count';
  return {
    id: def.id,
    event: typeof event === 'string' ? event : (eventNameOf(event) ?? ''),
    measure,
    property: m.property ?? '',
  };
};

const eventNameOf = (selector: unknown): string | undefined => {
  if (Array.isArray(selector)) return typeof selector[0] === 'string' ? selector[0] : undefined;
  if (typeof selector === 'object' && selector !== null && 'any_of' in selector) {
    const list: unknown = selector.any_of;
    return Array.isArray(list) && typeof list[0] === 'string' ? list[0] : undefined;
  }
  return undefined;
};

/** The weeks of a `last` range that Explore offers (4, 12, 26, 52); 12 for anything else. */
function weeksOf(range: unknown): number {
  const last =
    typeof range === 'object' && range !== null ? (range as { last?: unknown }).last : '';
  const m = /^(\d+)([wd])$/.exec(typeof last === 'string' ? last : '');
  if (!m) return 12;
  const weeks = m[2] === 'w' ? Number(m[1]) : Math.ceil(Number(m[1]) / 7);
  return [4, 12, 26, 52].includes(weeks) ? weeks : 12;
}

/** A saved trend or breakdown as Explore state; `undefined` for any other kind of query. */
export function exploreFromQuery(query: unknown): ExploreFromQuery | undefined {
  if (typeof query !== 'object' || query === null) return undefined;
  const kind: unknown = (query as { kind?: unknown }).kind;
  const grain: Grain = (query as { grain?: Grain | null }).grain ?? 'week';
  if (kind === 'trend') {
    const q = query as TrendQuery;
    return {
      mode: 'trend',
      rows: q.series.map(rowOf).slice(0, MAX_SERIES),
      formula: q.formula ?? '',
      grain,
      weeks: weeksOf(q.range),
      split: q.breakdown?.[0],
    };
  }
  if (kind === 'breakdown') {
    const q = query as BreakdownQuery;
    return {
      mode: 'breakdown',
      rows: [rowOf(q.measure)],
      formula: '',
      grain,
      weeks: weeksOf(q.range),
      split: q.fields[0],
    };
  }
  return undefined;
}
