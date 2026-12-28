import type { Paths } from '@wrapt/api-client/client';
import type { AnalyticsProperty, Dashboard, SavedInsight } from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  jsonBody,
  object,
  problem,
  roleOf,
  type Authed,
  expectedVersion,
  versionConflict,
} from './http';
import { mockWeb } from './web-analytics';
import { healthHandlers } from './analytics-health';
import { workspaceHandlers } from './product-workspaces';

/*
 * The Product analytics reads for `pnpm dev:mock` and the tests (DT6a E2), with the mockup's
 * fictional data (`mockup/data.js`: PRODUCT_METRICS, ANNOTATIONS, ATTRIBUTION, FUNNEL, COHORTS):
 * the metric catalog, metric series, the annotation registry, the impact readouts, ad hoc funnel
 * and retention results, and the "Product health" dashboard with its saved insights. The shapes are
 * the server's; the dashboard and insight writes have no screens yet.
 */

type Json<Op> = Op extends {
  responses: { 200: { content: { 'application/json': infer T } } };
}
  ? T
  : never;
type Body<Op> = Op extends { requestBody: { content: { 'application/json': infer T } } }
  ? T
  : never;

type MetricView = Json<Paths['/api/v1/analytics/catalog/metrics/{key}']['get']>;
type MetricQuery = Body<Paths['/api/v1/analytics/metrics/{key}:query']['post']>;
type MetricQueryResponse = Json<Paths['/api/v1/analytics/metrics/{key}:query']['post']>;
type Series = MetricQueryResponse['series'][number];
type Annotation = Json<Paths['/api/v1/analytics/annotations']['get']>['items'][number];
type AdHocQuery = Body<Paths['/api/v1/analytics:query']['post']>;
type AdHocResult = Json<Paths['/api/v1/analytics:query']['post']>;
type MetricUsage = Json<
  Paths['/api/v1/analytics/catalog/metrics/{key}/usages']['get']
>['items'][number];
type MetricVersion = Json<Paths['/api/v1/analytics/catalog/metrics/{key}/versions']['get']>[number];
type EventDefinition = Json<Paths['/api/v1/analytics/catalog/events/{namespace}/{name}']['get']>;
type TrackingPlan = Json<Paths['/api/v1/analytics/catalog/events/{namespace}/plan']['get']>;
type SeenEvent = Json<Paths['/api/v1/analytics/catalog/events']['get']>[number];
type Dimension = Json<Paths['/api/v1/analytics/catalog/dimensions']['get']>['items'][number];

export type ImpactReadout = Json<Paths['/api/v1/analytics/impact:query']['post']>['items'][number];

export interface MockProduct {
  metrics: MetricView[];
  /** Per metric key: the 12 weekly values (a ratio for `percent` metrics). */
  values: Map<string, number[]>;
  annotations: Annotation[];
  readouts: ImpactReadout[];
  /** Per metric key: the versions made inside the range, which `meta.definition_changes` reports. */
  definitionChanges: Map<string, { at: string; version: number }[]>;
  dashboards: Dashboard[];
  /** The setting `product.default_dashboard`, which the dashboard list reports. */
  defaultSlug: string;
  insights: SavedInsight[];
  /** Per metric key: what links to it (`GET .../usages`). */
  usages: Map<string, MetricUsage[]>;
  /** The event registry of the namespace (DT6b I2): strict mode, plan version and definitions. */
  registry: { strict: boolean; version: number; defs: EventDefinition[] };
  /** Nothing has sent an event yet (the setup on first launch). */
  quiet: boolean;
  /** What an app that was just connected has sent, oldest first: the live feed of one property. */
  arrived: { property: string; event: string; path: string; at: string }[];
  writes: {
    method: string;
    path: string;
    body: unknown;
    ifMatch?: string | null;
    idempotencyKey?: string | null;
  }[];
}

const WHEN = '2026-10-20T09:00:00Z';
const DATA_THROUGH = '2026-10-19T00:00:00Z';
const MAYA = MOCK_USERS[0]?.user.id ?? '';
const TOM = MOCK_USERS[1]?.user.id ?? '';
const WEEK_MS = 7 * 24 * 3600 * 1000;
const FIRST_WEEK = Date.parse('2026-07-27T00:00:00Z');
export const MOCK_WEEKS = [
  'Jul 27',
  'Aug 3',
  'Aug 10',
  'Aug 17',
  'Aug 24',
  'Aug 31',
  'Sep 7',
  'Sep 14',
  'Sep 21',
  'Sep 28',
  'Oct 5',
  'Oct 12',
];
const weekStart = (i: number): string => new Date(FIRST_WEEK + i * WEEK_MS).toISOString();
const id = (n: number): string => `00000000-0000-7000-8000-${String(n).padStart(12, '0')}`;

// ---- the catalog ---------------------------------------------------------------------------

interface MetricSeed {
  n: number;
  slug: string;
  name: string;
  type: MetricView['spec']['type'];
  format: 'number' | 'percent';
  direction: 'increase' | 'decrease';
  sentence: string;
  values: number[];
}
const SEEDS: MetricSeed[] = [
  {
    n: 1,
    slug: 'weekly_active_workspaces',
    name: 'Weekly active workspaces',
    type: 'unique',
    format: 'number',
    direction: 'increase',
    sentence: 'Distinct workspaces with an import or a Quality Check run in the week.',
    values: [182, 188, 193, 205, 211, 218, 224, 233, 241, 262, 281, 298],
  },
  {
    n: 2,
    slug: 'activation_rate',
    name: 'Activation rate',
    type: 'ratio',
    format: 'percent',
    direction: 'increase',
    sentence: 'Workspaces that started an import within 7 days of signing up.',
    values: [0.241, 0.246, 0.25, 0.248, 0.253, 0.251, 0.256, 0.259, 0.262, 0.304, 0.321, 0.336],
  },
  {
    n: 3,
    slug: 'imports_per_week',
    name: 'Imports / week',
    type: 'count',
    format: 'number',
    direction: 'increase',
    sentence: 'Imports started in the week.',
    values: [1460, 1520, 1610, 1890, 1950, 2010, 2140, 2230, 2310, 2780, 3120, 3390],
  },
  {
    n: 4,
    slug: 'quality_check_pass_rate',
    name: 'Quality Check pass rate',
    type: 'ratio',
    format: 'percent',
    direction: 'increase',
    sentence: 'Quality Check runs that passed, of all runs in the week.',
    values: [0.712, 0.708, 0.725, 0.73, 0.721, 0.744, 0.75, 0.742, 0.758, 0.761, 0.774, 0.78],
  },
];

/** Catalog metrics that are on no dashboard: a draft, a deprecated one and a web one. */
const EXTRA: (MetricSeed & Pick<MetricView, 'status' | 'source' | 'tags'> & { owner: string })[] = [
  {
    n: 5,
    slug: 'invites_per_workspace',
    name: 'Invites per workspace',
    type: 'ratio',
    format: 'number',
    direction: 'increase',
    sentence: 'Teammate invites sent, of all active workspaces in the week.',
    values: [0.8, 0.9, 0.9, 1, 1, 1.1, 1.1, 1.2, 1.2, 1.3, 1.4, 1.4],
    status: 'draft',
    source: 'product',
    tags: ['growth'],
    owner: TOM,
  },
  {
    n: 6,
    slug: 'legacy_signups',
    name: 'Legacy signups',
    type: 'count',
    format: 'number',
    direction: 'increase',
    sentence: 'Signups through the retired form.',
    values: [40, 38, 35, 30, 28, 20, 14, 9, 4, 2, 1, 0],
    status: 'deprecated',
    source: 'product',
    tags: [],
    owner: MAYA,
  },
  {
    n: 7,
    slug: 'docs_visitors',
    name: 'Docs visitors',
    type: 'unique',
    format: 'number',
    direction: 'increase',
    sentence: 'Distinct visitors of the documentation site in the week.',
    values: [900, 920, 960, 990, 1010, 1040, 1100, 1180, 1190, 1250, 1300, 1370],
    status: 'certified',
    source: 'web',
    tags: ['headline', 'web'],
    owner: TOM,
  },
];

function metricView(seed: MetricSeed): MetricView {
  return {
    certifications: [
      { at: WHEN, role: 'owner', user_id: MAYA, version: 1 },
      { at: WHEN, role: 'certifier', user_id: MAYA, version: 1 },
    ],
    certified_version: 1,
    created_at: WHEN,
    current_version: 1,
    description: seed.sentence,
    direction: seed.direction,
    id: id(900 + seed.n),
    key: `MET-${String(seed.n)}`,
    name: seed.name,
    namespace: 'acme',
    owner_id: MAYA,
    pending_version: false,
    precompute_segments: [],
    sentence: seed.sentence,
    slug: seed.slug,
    source: 'product',
    spec: {
      name: seed.name,
      namespace: 'acme',
      slug: seed.slug,
      source: 'product',
      type: seed.type,
      unit: 'account',
      format: seed.format,
      grain: 'week',
      direction: seed.direction,
      description: seed.sentence,
    },
    status: 'certified',
    tags: ['headline'],
    updated_at: WHEN,
    version: 1,
    yaml: `name: ${seed.name}\nslug: ${seed.slug}\n`,
  };
}

function extraView(seed: (typeof EXTRA)[number]): MetricView {
  const view = metricView(seed);
  const certified = seed.status === 'certified';
  return {
    ...view,
    owner_id: seed.owner,
    source: seed.source,
    spec: { ...view.spec, source: seed.source },
    status: seed.status,
    tags: seed.tags,
    certified_version: certified || seed.status === 'deprecated' ? 1 : null,
    certifications: certified ? view.certifications : [],
    ...(seed.status === 'deprecated' ? { deprecated_at: WHEN } : {}),
  };
}

function initialUsages(): Map<string, MetricUsage[]> {
  return new Map([
    [
      'MET-2',
      [
        {
          entity_type: 'experiment',
          key: 'AB-13',
          kind: 'about',
          linked_at: WHEN,
          module: 'ab',
          state: 'running',
          title: 'Shorter onboarding',
        },
        {
          entity_type: 'dashboard',
          key: 'dashboard:product-health',
          kind: 'shows',
          linked_at: WHEN,
          module: 'product',
          title: 'Product health',
        },
      ],
    ],
    [
      'MET-1',
      [
        {
          entity_type: 'dashboard',
          key: 'dashboard:product-health',
          kind: 'shows',
          linked_at: WHEN,
          module: 'product',
          title: 'Product health',
        },
      ],
    ],
  ]);
}

// ---- annotations and readouts --------------------------------------------------------------

const ANNOTATION_SEEDS: {
  n: number;
  week: number;
  ref: string;
  label: string;
  kind: Annotation['kind'];
}[] = [
  { n: 1, week: 3, ref: 'T-195', label: 'Server-side CLI ingestion', kind: 'data' },
  { n: 2, week: 7, ref: 'AB-11', label: 'AB-11 concluded: kept control', kind: 'experiment' },
  { n: 3, week: 9, ref: 'T-197', label: 'Faster report generation shipped', kind: 'release' },
  { n: 4, week: 10, ref: 'AB-13', label: 'AB-13 started', kind: 'experiment' },
];

function annotation(seed: (typeof ANNOTATION_SEEDS)[number]): Annotation {
  const task = seed.ref.startsWith('T-');
  return {
    id: id(800 + seed.n),
    namespace: 'acme',
    kind: seed.kind,
    at: weekStart(seed.week),
    scope: {},
    ref: seed.ref,
    label: seed.label,
    // Experiments are Phase 5 rows: entered by hand here, with no source task.
    source: task ? 'auto' : 'manual',
    origin: task ? 'task' : 'manual',
    ...(task ? { source_entity_id: id(700 + seed.n) } : { created_by: MAYA }),
    created_at: WHEN,
    restricted: false,
  };
}

const ACTIVATION = 'MET-2';
const base = {
  metric_key: ACTIVATION,
  metric_version: 1,
  method: 'pre/post (observational)',
  trend_disagrees: false,
  confounders: [],
  flags: [] as string[],
  checked_dimensions: ['property', 'country'],
  data_through: DATA_THROUGH,
  computed_at: WHEN,
};

function initialReadouts(): ImpactReadout[] {
  return [
    {
      ...base,
      annotation_id: id(803),
      status: 'final',
      estimate: 0.042,
      ci_low: 0.026,
      ci_high: 0.058,
      n_pre: 4,
      n_post: 3,
      pre: { from: weekStart(5), to: weekStart(9), value: 0.2615 },
      post: { from: weekStart(9), to: weekStart(12), value: 0.3035 },
      final_at: '2026-10-19T06:00:00Z',
    },
    // Experiment rows: Phase 5 owns their statistics, so there is no pre/post readout.
    ...[802, 804].map((n): ImpactReadout => ({
      ...base,
      annotation_id: id(n),
      status: 'insufficient_data',
    })),
    // Three weeks before the change: too few for numbers.
    { ...base, annotation_id: id(801), status: 'insufficient_data', n_pre: 3, n_post: 8 },
  ];
}

// ---- dashboards and insights ---------------------------------------------------------------

const FUNNEL_STEPS: [string, string, number, [number, number]][] = [
  ['Signed up', 'account_created', 1240, [620, 620]],
  ['Connected a repo', 'repo_connected', 868, [449, 419]],
  ['Reports generated', 'report_generated', 702, [352, 350]],
  ['First import', 'import_started', 391, [178, 213]],
  ['Invited a teammate', 'teammate_invited', 164, [76, 88]],
];
const COHORTS: [string, number, number[]][] = [
  ['2026-08-24', 96, [100, 62, 51, 46, 43, 41, 40, 39]],
  ['2026-08-31', 104, [100, 60, 50, 45, 42, 41, 39]],
  ['2026-09-07', 111, [100, 63, 53, 47, 44, 42]],
  ['2026-09-14', 118, [100, 61, 52, 48, 45]],
  ['2026-09-21', 126, [100, 64, 55, 50]],
  ['2026-09-28', 163, [100, 70, 61]],
  ['2026-10-05', 171, [100, 72]],
  ['2026-10-12', 158, [100]],
];

const FUNNEL_QUERY: AdHocQuery = {
  kind: 'funnel',
  namespace: 'acme',
  order: 'ordered',
  unit: 'account',
  window: '30d',
  range: { last: '30d' },
  steps: FUNNEL_STEPS.map(([, event]) => ({ event })),
};
const RETENTION_QUERY: AdHocQuery = {
  kind: 'retention',
  namespace: 'acme',
  mode: 'bounded',
  period: 'week',
  periods: 8,
  unit: 'account',
  range: { last: '8w' },
  cohort: 'account_created',
  return: { any_event: true },
};

const insight = (n: number, kind: SavedInsight['kind'], name: string, query: AdHocQuery) =>
  ({
    id: id(600 + n),
    kind,
    name,
    namespace: 'acme',
    owner_id: MAYA,
    query: query as unknown as Record<string, never>,
    version: 1,
    created_at: WHEN,
    created_by: MAYA,
    updated_at: WHEN,
    updated_by: MAYA,
  }) satisfies SavedInsight;

function initialDashboards(): Dashboard[] {
  return [
    {
      slug: 'product-health',
      name: 'Product health',
      description: '',
      namespace: 'acme',
      notes_md: '',
      owner_id: MAYA,
      cards: [
        ...SEEDS.map((s) => ({ kind: 'metric' as const, metric_key: `MET-${String(s.n)}` })),
        { kind: 'insight' as const, insight_id: id(601) },
        { kind: 'insight' as const, insight_id: id(602) },
      ],
      version: 1,
      created_at: WHEN,
      created_by: MAYA,
      updated_at: WHEN,
      updated_by: MAYA,
    },
  ];
}

function initial(): MockProduct {
  return {
    metrics: [...SEEDS.map(metricView), ...EXTRA.map(extraView)],
    values: new Map([...SEEDS, ...EXTRA].map((s) => [`MET-${String(s.n)}`, s.values])),
    annotations: ANNOTATION_SEEDS.map(annotation),
    readouts: initialReadouts(),
    definitionChanges: new Map(),
    dashboards: initialDashboards(),
    defaultSlug: 'product-health',
    insights: [
      insight(1, 'funnel', 'Activation funnel', FUNNEL_QUERY),
      insight(2, 'retention', 'Weekly retention by signup cohort', RETENTION_QUERY),
    ],
    usages: initialUsages(),
    registry: { strict: false, version: 1, defs: [] },
    quiet: false,
    arrived: [],
    writes: [],
  };
}

/**
 * The app properties the sub-title names. They join the property admin list that the web mock
 * serves (`/analytics/properties`) instead of its seed, so the Web screens' lists stay as DT5a
 * made them.
 */
function seedAppProperties(): void {
  const have = new Set(mockWeb.admin.map((p) => p.slug));
  const apps: AnalyticsProperty[] = ['app', 'cli']
    .filter((part) => !have.has(`acme-${part}`))
    .map((part, i) => ({
      id: 3 + i,
      slug: `acme-${part}`,
      name: `acme-${part}`,
      kind: 'app',
      namespace: 'acme',
      timezone: 'UTC',
      cookie_domain: null,
      internal_networks: [],
      hosts: [],
      browser_keys: [],
      write_keys: [],
      consent_policy: { version: 1, created_at: WHEN, default_mode: 'full', modes: {} },
      created_at: WHEN,
      updated_at: WHEN,
      version: 1,
    }));
  mockWeb.admin.push(...apps);
}

export const mockProduct: MockProduct = initial();
seedAppProperties();

export function resetMockProduct(): void {
  Object.assign(mockProduct, initial());
  seedAppProperties();
}

// ---- helpers -------------------------------------------------------------------------------

const notFound = () => problem(404, 'not_found', 'Not found');

function guard(request: Request, write: boolean): Authed | Response {
  const auth = write ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'guest' ? notFound() : auth;
}

const isString = (v: unknown): v is string => typeof v === 'string';

/** `last: '12w'` or `'30d'` to a number of weekly buckets (at least one). */
function weeksOf(range: unknown): number {
  if (!object(range)) return 12;
  const last = range['last'];
  if (isString(last)) {
    const m = /^(\d+)([dwm])$/.exec(last);
    if (m) {
      const n = Number(m[1]);
      return Math.max(1, m[2] === 'd' ? Math.ceil(n / 7) : m[2] === 'w' ? n : n * 4);
    }
  }
  const from = range['from'];
  const to = range['to'];
  if (isString(from) && isString(to))
    return Math.max(1, Math.round((Date.parse(to) - Date.parse(from)) / WEEK_MS));
  return 12;
}

/** The weekly series of a metric, its `n` last buckets; `shift` weeks earlier for a comparison. */
function seriesOf(key: string, n: number, shift = 0): Series {
  const values = mockProduct.values.get(key) ?? [];
  const percent = mockProduct.metrics.find((m) => m.key === key)?.spec.format === 'percent';
  // Before the 12 stored weeks the history is a calm 6 % below the first value.
  const at = (i: number): number => {
    const v = values[i];
    if (v !== undefined) return v;
    const first = values[0] ?? 0;
    return percent ? Math.round(first * 940) / 1000 : Math.round(first * 0.94);
  };
  const points: Series['points'] = [];
  for (let i = values.length - Math.min(n, 24) - shift; i < values.length - shift; i++) {
    points.push({
      t: weekStart(i),
      value: at(Math.max(i, 0)),
      complete: true,
      units: null,
    });
  }
  return { segment: {}, points };
}

function metricResponse(key: string, body: MetricQuery): MetricQueryResponse | undefined {
  const metric = mockProduct.metrics.find((m) => m.key === key);
  if (!metric) return undefined;
  const n = Math.min(weeksOf(body.range), 12);
  const split = body.segments?.[0];
  // Every filter keeps about half of what is left (a ratio stays as it is).
  const keep = metric.spec.format === 'percent' ? 1 : 0.5 ** (body.filters?.length ?? 0);
  const filtered = (s: Series): Series => ({
    ...s,
    points: s.points.map((p) => ({
      ...p,
      value: p.value == null || keep === 1 ? (p.value ?? null) : Math.round(p.value * keep),
    })),
  });
  return {
    series: [filtered(seriesOf(key, n))].map((s) =>
      split ? { ...s, segment: { [split]: 'all' } } : s,
    ),
    ...(body.compare ? { compare: [filtered(seriesOf(key, n, n))] } : {}),
    meta: {
      version: metric.certified_version ?? 1,
      format: metric.spec.format ?? 'number',
      unit: metric.spec.unit,
      direction: metric.direction,
      description: metric.sentence,
      freshness: DATA_THROUGH,
      query_id: `qid-${key.toLowerCase()}`,
      sampled: false,
      deprecated: false,
      definition_changes: mockProduct.definitionChanges.get(key) ?? [],
    },
  };
}

function adHoc(query: AdHocQuery, pii: boolean): AdHocResult {
  const meta = {
    freshness: DATA_THROUGH,
    query_id: 'qid-adhoc',
    sampled: false,
  };
  if (query.kind === 'funnel') {
    const split = isString(query.breakdown) && query.breakdown !== '';
    // The steps asked for decide how many rows come back; beyond the five seeds the counts halve.
    const wanted = Array.isArray(query.steps) ? query.steps.length : FUNNEL_STEPS.length;
    const seeds = Array.from(
      { length: wanted },
      (_, i): [string, string, number, [number, number]] => {
        const seed = FUNNEL_STEPS[i];
        if (seed) return seed;
        const last = FUNNEL_STEPS[FUNNEL_STEPS.length - 1] ?? ['', '', 100, [50, 50]];
        const f = 2 ** (i - FUNNEL_STEPS.length + 1);
        return [
          '',
          '',
          Math.round(last[2] / f),
          [Math.round(last[3][0] / f), Math.round(last[3][1] / f)],
        ];
      },
    );
    const steps = (arm?: 0 | 1) =>
      seeds.map(([, , total, ab], i) => {
        const count = arm === undefined ? total : ab[arm];
        const prev = seeds[i - 1];
        const before = prev ? (arm === undefined ? prev[2] : prev[3][arm]) : count;
        const top = seeds[0];
        const first = top ? (arm === undefined ? top[2] : top[3][arm]) : count;
        return { step: i + 1, count, from_first: count / first, from_previous: count / before };
      });
    const drop = isObject(query.dropoff) ? dropoffOf(query, steps(), pii) : undefined;
    return {
      kind: 'funnel',
      meta,
      ...(drop ? { dropoff: drop } : {}),
      funnels: split
        ? [
            { segment: 'control', steps: steps(0) },
            { segment: 'B', steps: steps(1) },
          ]
        : [{ segment: '', steps: steps() }],
    };
  }
  if (query.kind === 'retention') {
    return {
      kind: 'retention',
      meta,
      cohorts: COHORTS.map(([cohort, size, shares]) => ({
        cohort: `${cohort}T00:00:00Z`,
        size,
        returned: shares.map((s) => Math.round((size * s) / 100)),
        share: shares.map((s) => s / 100),
        segment: '',
      })),
    };
  }
  if (query.kind === 'live') return liveResult(query, pii, meta);
  if (query.kind === 'breakdown') {
    const fields = Array.isArray(query.fields) ? query.fields : [];
    const field = fields[0] ?? 'country';
    if (field === 'schema_status') {
      const share: [string, number][] = [
        ['planned', 0.93],
        ['unplanned', 0.06],
        ['violation', 0.01],
      ];
      return {
        kind: 'breakdown',
        meta,
        rows: share.map(([value, part]) => ({
          values: { schema_status: value },
          value: Math.round(2210 * part),
          units: null,
        })),
      };
    }
    const total = 3390;
    return {
      kind: 'breakdown',
      meta,
      rows: BREAKDOWN_VALUES.map(([value, share]) => ({
        values: { [field]: value },
        value: Math.round(total * share),
        units: Math.round(total * share * 0.3),
      })),
    };
  }
  if (query.kind !== 'trend')
    return { kind: 'trend', meta, series: [{ id: 'A', ...seriesOf('MET-1', 12) }] };
  // A trend: one series per definition (A to F), scaled by its position, and the formula series.
  const defs = Array.isArray(query.series) && query.series.length > 0 ? query.series : [];
  const n = Math.min(weeksOf(query.range), 12);
  const base = seriesOf('MET-3', n);
  const scaled = (factor: number): Series['points'] =>
    base.points.map((p) => ({ ...p, value: Math.round((p.value ?? 0) * factor) }));
  const series: Series[] = defs.map((d, i) => ({
    id: d.id,
    segment: {},
    points: scaled(1 / (i + 1)),
  }));
  if (isString(query.formula) && query.formula.trim() !== '')
    series.push({ id: 'formula', segment: {}, points: scaled(0.5) });
  return {
    kind: 'trend',
    meta,
    series,
    ...(query.compare ? { compare: [{ segment: {}, points: scaled(0.8) }] } : {}),
  };
}

/**
 * The live feed (`kind: 'live'`): the mockup's twelve stream events (`STREAM_EVENTS`), newest
 * first, two minutes apart up to the data's freshness. Ids of people and accounts only with
 * `analytics.pii`; the filters of `user_id`, `account_id` and `event` narrow it; `after` (a cursor
 * `<ms>:<uuid>`) returns what is newer.
 */
const STREAM_SEED: [string, string, string, string][] = [
  ['import_started', 'northwind', 'u_1000', '/imports'],
  ['quality_check_passed', 'pinecrest', 'u_1001', '/gates'],
  ['report_generated', 'kestrel-trial', 'u_1002', '/reports'],
  ['import_captured', 'quillstack', 'u_1003', '/imports'],
  ['quality_check_failed', 'northwind', 'u_1000', '/gates'],
  ['source_linked', 'fernhill', 'u_1004', '/reports'],
  ['cli_installed', 'tessellate-trial', 'u_1005', '/cli'],
  ['export_downloaded', 'pinecrest', 'u_1001', '/exports'],
  ['import_started', 'quillstack', 'u_1003', '/imports'],
  ['experiment_exposure', 'northwind', 'u_1000', '/onboarding'],
  ['repo_connected', 'tessellate-trial', 'u_1005', '/repos'],
  ['import_captured', 'northwind', 'u_1000', '/imports'],
];
/** The mockup lists `STREAM_EVENTS[(i * 5) % 12]` for row `i`. */
const STREAM: [string, string, string, string][] = Array.from(
  { length: 12 },
  (_, i) => STREAM_SEED[(i * 5) % 12] as [string, string, string, string],
);
const LIVE_NOW = Date.parse('2026-10-19T11:39:00Z');

function liveResult(query: AdHocQuery, pii: boolean, meta: AdHocResult['meta']): AdHocResult {
  const q = query as AdHocQuery & {
    filters?: { field: string; op: string; value?: unknown }[];
    after?: string | null;
    limit?: number | null;
  };
  const property = (q.filters ?? []).find((f) => f.field === 'property')?.value;
  const own = mockProduct.arrived.filter((e) => e.property === property).toReversed();
  const seeds = STREAM.map(([event, account, user, path], i) => ({
    account,
    user,
    shown: {
      uuid: `00000000-0000-7000-8000-${String(i + 1).padStart(12, '0')}`,
      // The mockup's `13:39:00`, `13:37:17`, ...: two minutes apart, seconds `i * 17 % 60`, in Berlin.
      timestamp: new Date(LIVE_NOW - i * 120_000 + ((i * 17) % 60) * 1000).toISOString(),
      event,
      path,
      country: i % 3 === 0 ? 'DE' : 'US',
      device_type: 'desktop',
      referrer_domain: '',
      ...(pii ? { account_id: account, user_id: user } : {}),
    },
  }));
  const stored =
    property === undefined
      ? seeds
      : own.map(({ event, path, at }, i) => ({
          account: '',
          user: '',
          shown: {
            uuid: `00000000-0000-7000-9100-${String(own.length - i).padStart(12, '0')}`,
            timestamp: at,
            event,
            path,
            country: 'DE',
            device_type: 'desktop',
            referrer_domain: '',
          },
        }));
  const filters = (q.filters ?? []).filter((f) => f.field !== 'property');
  const afterMs = q.after ? Number(q.after.split(':')[0]) : null;
  const events = stored
    .filter((row) =>
      filters.every((f) => {
        if (f.op !== 'eq') return true;
        const fields: Record<string, string> = {
          event: row.shown.event,
          account_id: row.account,
          user_id: row.user,
        };
        return fields[f.field] === f.value;
      }),
    )
    .map((row) => row.shown)
    .filter((e) => afterMs === null || Date.parse(e.timestamp) > afterMs)
    .slice(0, q.limit ?? 50);
  const newest = events[0];
  return {
    kind: 'live',
    meta,
    events,
    cursor: newest ? `${String(Date.parse(newest.timestamp))}:${newest.uuid}` : (q.after ?? null),
  };
}

const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const DROPOFF_ACCOUNTS = [
  'Northwind Labs',
  'Birchwood Systems',
  'Cobalt Mill',
  'Delta Harbor',
  'Elm Street Dev',
  'Fjord Software',
  'Granite Peak',
  'Harbor Light',
  'Iron Meadow',
  'Juniper Works',
  'Kestrel Apps',
  'Lumen Forge',
];

const DROPOFF_PEOPLE = [
  'Ada Berg',
  'Ben Cole',
  'Cara Dunn',
  'Dev Ellis',
  'Eli Frost',
  'Fay Gray',
  'Gus Hale',
  'Hana Ito',
  'Ivo Joon',
  'Jade Kerr',
  'Kai Lund',
  'Lia Moss',
];

/**
 * The drop-off of a funnel step (DT4b): `total` units reached the step and not the next. Accounts
 * are listed for everyone; people and visitors only with `analytics.pii`, else the list is empty.
 */
function dropoffOf(
  query: Record<string, unknown>,
  steps: { step: number; count: number }[],
  pii: boolean,
): {
  step: number;
  total: number;
  units: { unit: string; user_id?: string | null; name?: string | null }[];
} {
  const request = query['dropoff'] as { step?: number; limit?: number | null };
  const step = request.step ?? 1;
  const total = Math.max(
    0,
    (steps.find((s) => s.step === step)?.count ?? 0) -
      (steps.find((s) => s.step === step + 1)?.count ?? 0),
  );
  const limit = Math.min(request.limit ?? 100, 100, total, DROPOFF_ACCOUNTS.length);
  const account = query['unit'] !== 'user' && query['unit'] !== 'visitor';
  if (!account && !pii) return { step, total, units: [] };
  // The server returns the id as `unit` and the name to show as `name` (rule 6): the account's
  // name for everyone, a person's name with `analytics.pii` only.
  return {
    step,
    total,
    units: DROPOFF_ACCOUNTS.slice(0, limit).map((name, i) =>
      account
        ? { unit: `acct_${name.toLowerCase().replace(/[^a-z0-9]+/g, '_')}`, name }
        : {
            unit: `0192f3a0-0000-7000-8000-0000000007${String(10 + i)}`,
            user_id: `u_${String(1000 + i)}`,
            name: DROPOFF_PEOPLE[i] ?? name,
          },
    ),
  };
}

const BREAKDOWN_VALUES: [string, number][] = [
  ['DE', 0.4],
  ['US', 0.35],
  ['FR', 0.15],
  ['NL', 0.1],
];

/** The readout of an annotation for a metric: the stored one, else too little data. */
function readoutFor(annotationId: string, metricKey: string): ImpactReadout {
  return (
    mockProduct.readouts.find(
      (r) => r.annotation_id === annotationId && r.metric_key === metricKey,
    ) ?? {
      ...base,
      annotation_id: annotationId,
      metric_key: metricKey,
      status: 'insufficient_data',
    }
  );
}

/** Biggest effect first; readouts without numbers last, in annotation time order. */
function ranked(items: ImpactReadout[]): ImpactReadout[] {
  const at = (r: ImpactReadout): number =>
    Date.parse(mockProduct.annotations.find((a) => a.id === r.annotation_id)?.at ?? WHEN);
  return [...items].sort(
    (a, b) => Math.abs(b.estimate ?? 0) - Math.abs(a.estimate ?? 0) || at(a) - at(b),
  );
}

// ---- handlers ------------------------------------------------------------------------------

const DIMENSIONS: Dimension[] = [
  { name: 'event', kind: 'event', value_type: 'string', description: 'The event name.' },
  { name: 'property', kind: 'event', value_type: 'string', description: 'The property slug.' },
  { name: 'version', kind: 'event', value_type: 'string', description: 'The app version.' },
  { name: 'country', kind: 'event', value_type: 'string', description: 'The visitor country.' },
  { name: 'properties.*', kind: 'property', value_type: 'any', description: 'Any event property.' },
  { name: 'account.plan', kind: 'account', value_type: 'string', description: 'The plan.' },
];

const SEEN: SeenEvent[] = [
  ['import_started', 3390],
  ['quality_check_passed', 2644],
  ['report_generated', 702],
  ['import_captured', 2210],
  ['quality_check_failed', 746],
  ['source_linked', 1530],
  ['cli_installed', 412],
  ['export_downloaded', 3022],
  ['repo_connected', 868],
  ['experiment_exposure', 1240],
].map(([event, count]) => ({
  event: String(event),
  count: Number(count),
  first_seen: '2026-07-27T08:00:00Z',
  last_seen: '2026-10-19T08:00:00Z',
  description: '',
  namespace: 'acme',
  property_count: 0,
  registered: false,
  volume_7d: Number(count),
}));

/**
 * The merged catalog (`CatalogEvent`): every seen event, with the registry's status, owner,
 * description and property count where it has a definition, and the definitions nothing has sent
 * yet (volume 0).
 */
function catalogEvents(): SeenEvent[] {
  if (mockProduct.quiet) return [];
  const defs = mockProduct.registry.defs;
  const row = (e: SeenEvent): SeenEvent => {
    const def = defs.find((d) => d.namespace === e.namespace && d.name === e.event);
    return def
      ? {
          ...e,
          registered: true,
          status: def.status,
          description: def.description,
          owner_id: def.owner_id ?? null,
          property_count: def.properties.length,
        }
      : e;
  };
  const silent = defs
    .filter((d) => !SEEN.some((e) => e.namespace === d.namespace && e.event === d.name))
    .map((d): SeenEvent => ({
      event: d.name,
      namespace: d.namespace,
      count: 0,
      volume_7d: 0,
      first_seen: null,
      last_seen: null,
      description: d.description,
      owner_id: d.owner_id ?? null,
      property_count: d.properties.length,
      registered: true,
      status: d.status,
    }));
  return [...SEEN.map(row), ...silent];
}

/** The registry definition of an event: the seen ones are active and undescribed. */
function definitionOf(namespace: string, name: string): EventDefinition | undefined {
  const own = mockProduct.registry.defs.find((d) => d.namespace === namespace && d.name === name);
  if (own) return own;
  const seen = SEEN.find((e) => e.event === name && e.namespace === namespace);
  return seen
    ? {
        id: `evt-${name}`,
        namespace,
        name,
        description: '',
        status: 'active',
        source: 'any',
        properties: [],
        plan_version: mockProduct.registry.version,
        version: 1,
        created_at: WHEN,
        updated_at: WHEN,
      }
    : undefined;
}

/** Stores a definition (new or changed) and bumps the plan version. */
function saveDefinition(def: EventDefinition): EventDefinition {
  const next = { ...def, version: def.version + 1, updated_at: WHEN };
  const rest = mockProduct.registry.defs.filter((d) => d.id !== def.id);
  mockProduct.registry = {
    ...mockProduct.registry,
    version: mockProduct.registry.version + 1,
    defs: [...rest, next],
  };
  return next;
}

const planOf = (namespace: string): TrackingPlan => ({
  namespace,
  strict: mockProduct.registry.strict,
  version: mockProduct.registry.version,
  events: SEEN.filter((e) => e.namespace === namespace).length,
});

export const productHandlers: HttpHandler[] = [
  http.get('/api/v1/analytics/catalog/metrics', ({ request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const q = new URL(request.url).searchParams;
    const text = (q.get('q') ?? '').toLowerCase();
    const items = mockProduct.metrics.filter(
      (m) =>
        (text === '' ||
          [m.key, m.slug, m.name, m.description].some((v) => v.toLowerCase().includes(text))) &&
        (!q.get('status') || m.status === q.get('status')) &&
        (!q.get('source') || m.source === q.get('source')) &&
        (!q.get('namespace') || m.namespace === q.get('namespace')) &&
        (!q.get('tag') || m.tags.includes(q.get('tag') ?? '')),
    );
    return HttpResponse.json({
      items: items.map(
        ({
          certified_version,
          current_version,
          key,
          name,
          namespace,
          owner_id,
          slug,
          source,
          status,
          tags,
          updated_at,
        }) => ({
          usage_count: mockProduct.usages.get(key)?.length ?? 0,
          certified_version,
          current_version,
          key,
          name,
          namespace,
          owner_id,
          slug,
          source,
          status,
          tags,
          updated_at,
        }),
      ),
      next_cursor: null,
    });
  }),
  http.post('/api/v1/analytics/catalog/metrics', async ({ request }) => {
    const auth = guard(request, true);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const spec = body['spec'];
    if (!object(spec) || !isString(spec['name']) || spec['name'].trim() === '')
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [{ pointer: '/spec/name', code: 'required', message: 'Give the metric a name.' }],
      });
    if (!isString(spec['slug']) || !/^[a-z][a-z0-9_]{1,63}$/.test(spec['slug']))
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [
          { pointer: '/spec/slug', code: 'invalid', message: 'Use lower-case letters and digits.' },
        ],
      });
    const slug = spec['slug'];
    if (mockProduct.metrics.some((m) => m.slug === slug))
      return problem(409, 'conflict', 'A metric with this slug exists');
    mockProduct.writes.push({ method: 'POST', path: '/api/v1/analytics/catalog/metrics', body });
    const n = 100 + mockProduct.metrics.length;
    const made: MetricView = {
      ...metricView({
        n,
        slug,
        name: spec['name'].trim(),
        type: spec['type'] as MetricView['spec']['type'],
        format: 'number',
        direction: 'increase',
        sentence: isString(spec['description']) ? spec['description'] : '',
        values: [],
      }),
      certifications: [],
      certified_version: null,
      owner_id: auth.user.user.id,
      status: 'draft',
      tags: [],
      spec: spec as unknown as MetricView['spec'],
    };
    mockProduct.metrics.push(made);
    return HttpResponse.json(made, {
      status: 201,
      headers: { Location: `/api/v1/analytics/catalog/metrics/${made.key}`, ETag: '"1"' },
    });
  }),
  http.get<{ key: string }>(
    '/api/v1/analytics/catalog/metrics/:key/usages',
    ({ params, request }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      if (!mockProduct.metrics.some((m) => m.key === params.key)) return notFound();
      return HttpResponse.json({
        items: mockProduct.usages.get(params.key) ?? [],
        truncated: false,
      });
    },
  ),
  http.get<{ key: string }>(
    '/api/v1/analytics/catalog/metrics/:key/versions',
    ({ params, request }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      const found = mockProduct.metrics.find((m) => m.key === params.key);
      if (!found) return notFound();
      const versions: MetricVersion[] = Array.from({ length: found.current_version }, (_, i) => ({
        computation_hash: `${String(i + 1).padStart(2, '0')}ab`.repeat(16),
        created_at: WHEN,
        created_by: found.owner_id ?? MAYA,
        key: found.key,
        spec: found.spec,
        version: found.current_version - i,
      }));
      return HttpResponse.json(versions);
    },
  ),
  ...(['certify', 'deprecate'] as const).map((action) =>
    http.post<{ key: string }>(
      `/api/v1/analytics/catalog/metrics/:key\\:${action}`,
      ({ params, request }) => {
        const auth = guard(request, true);
        if (auth instanceof Response) return auth;
        const found = mockProduct.metrics.find((m) => m.key === params.key);
        if (!found) return notFound();
        const expected = expectedVersion(request);
        if (expected instanceof Response) return expected;
        if (expected === undefined) return problem(428, 'precondition_required', 'Send If-Match');
        if (expected !== found.version) return versionConflict(found);
        mockProduct.writes.push({
          method: 'POST',
          path: `/api/v1/analytics/catalog/metrics/${found.key}:${action}`,
          body: null,
          ifMatch: request.headers.get('If-Match'),
          idempotencyKey: request.headers.get('Idempotency-Key'),
        });
        if (action === 'certify') {
          found.status = 'certified';
          found.certified_version = found.current_version;
          found.pending_version = false;
          found.certifications = [
            {
              at: WHEN,
              role: 'owner',
              user_id: found.owner_id ?? MAYA,
              version: found.current_version,
            },
            {
              at: WHEN,
              role: 'certifier',
              user_id: auth.user.user.id,
              version: found.current_version,
            },
          ];
        } else {
          found.status = 'deprecated';
          found.deprecated_at = new Date().toISOString();
        }
        found.version += 1;
        found.updated_at = new Date().toISOString();
        return HttpResponse.json(found, { headers: { ETag: `"${String(found.version)}"` } });
      },
    ),
  ),
  http.get<{ key: string }>('/api/v1/analytics/catalog/metrics/:key', ({ params, request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const found = mockProduct.metrics.find((m) => m.key === params.key);
    return found
      ? HttpResponse.json(found, { headers: { ETag: `"${String(found.version)}"` } })
      : notFound();
  }),
  http.get('/api/v1/analytics/catalog/dimensions', ({ request }) => {
    const auth = guard(request, false);
    return auth instanceof Response ? auth : HttpResponse.json({ items: DIMENSIONS });
  }),
  http.get('/api/v1/analytics/catalog/events', ({ request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const namespace = new URL(request.url).searchParams.get('namespace');
    return HttpResponse.json(
      catalogEvents().filter((e) => !namespace || e.namespace === namespace),
    );
  }),
  http.get<{ namespace: string }>(
    '/api/v1/analytics/catalog/events/:namespace/plan',
    ({ params, request }) => {
      const auth = guard(request, false);
      return auth instanceof Response ? auth : HttpResponse.json(planOf(params.namespace));
    },
  ),
  http.patch<{ namespace: string }>(
    '/api/v1/analytics/catalog/events/:namespace/plan',
    async ({ params, request }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      if (roleOf(auth) !== 'admin') return problem(403, 'forbidden', 'Administrators only');
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      mockProduct.registry = {
        ...mockProduct.registry,
        strict: body['strict'] === true,
        version: mockProduct.registry.version + 1,
      };
      return HttpResponse.json(planOf(params.namespace));
    },
  ),
  http.get<{ namespace: string }>(
    '/api/v1/analytics/catalog/events/:namespace/plan/versions',
    ({ params, request }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      return HttpResponse.json(
        Array.from({ length: mockProduct.registry.version }, (_, i) => ({
          namespace: params.namespace,
          version: mockProduct.registry.version - i,
          strict: mockProduct.registry.strict,
          change: i === mockProduct.registry.version - 1 ? 'Initial plan' : 'Plan changed',
          created_at: WHEN,
        })),
      );
    },
  ),
  http.get<{ namespace: string; n: string }>(
    '/api/v1/analytics/catalog/events/:namespace/plan/versions/:n',
    ({ params, request }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      const n = Number(params.n);
      return n >= 1 && n <= mockProduct.registry.version
        ? HttpResponse.json({
            namespace: params.namespace,
            version: n,
            strict: mockProduct.registry.strict,
            change: n === 1 ? 'Initial plan' : 'Plan changed',
            created_at: WHEN,
          })
        : notFound();
    },
  ),
  http.get<{ namespace: string; name: string }>(
    '/api/v1/analytics/catalog/events/:namespace/:name',
    ({ params, request }) => {
      const auth = guard(request, false);
      if (auth instanceof Response) return auth;
      const found = definitionOf(params.namespace, params.name);
      return found
        ? HttpResponse.json(found, { headers: { ETag: `"${String(found.version)}"` } })
        : notFound();
    },
  ),
  http.patch<{ namespace: string; name: string }>(
    '/api/v1/analytics/catalog/events/:namespace/:name',
    async ({ params, request }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      const found = definitionOf(params.namespace, params.name);
      if (!found) return notFound();
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const { description, status, source } = body as Partial<EventDefinition>;
      return HttpResponse.json(
        saveDefinition({
          ...found,
          ...(description === undefined ? {} : { description }),
          ...(status === undefined ? {} : { status }),
          ...(source === undefined ? {} : { source }),
        }),
      );
    },
  ),
  http.patch<{ namespace: string; name: string; property: string }>(
    '/api/v1/analytics/catalog/events/:namespace/:name/properties/:property',
    async ({ params, request }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      const found = definitionOf(params.namespace, params.name);
      if (!found) return notFound();
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const property = { ...body, name: params.property } as EventDefinition['properties'][number];
      return HttpResponse.json(
        saveDefinition({
          ...found,
          properties: [...found.properties.filter((p) => p.name !== params.property), property],
        }),
      );
    },
  ),
  http.delete<{ namespace: string; name: string; property: string }>(
    '/api/v1/analytics/catalog/events/:namespace/:name/properties/:property',
    ({ params, request }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      const found = definitionOf(params.namespace, params.name);
      if (!found) return notFound();
      return HttpResponse.json(
        saveDefinition({
          ...found,
          properties: found.properties.filter((p) => p.name !== params.property),
        }),
      );
    },
  ),
  http.post<{ namespace: string; name: string }>(
    '/api/v1/analytics/catalog/events/:namespace/:name\\:deprecate',
    ({ params, request }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      const found = definitionOf(params.namespace, params.name);
      if (!found) return notFound();
      return HttpResponse.json(
        saveDefinition({ ...found, status: 'deprecated', deprecated_at: WHEN }),
      );
    },
  ),
  http.post<{ key: string }>(
    '/api/v1/analytics/metrics/:key\\:query',
    async ({ request, params }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      if (!object(body['range']))
        return problem(422, 'validation_failed', 'Invalid body', {
          errors: [{ pointer: '/range', code: 'required', message: 'Give a range.' }],
        });
      const result = metricResponse(params.key, body as unknown as MetricQuery);
      return result ? HttpResponse.json(result) : notFound();
    },
  ),
  http.post('/api/v1/analytics\\:query', async ({ request }) => {
    const auth = guard(request, true);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (!isString(body['kind']))
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [{ pointer: '/kind', code: 'required', message: 'Choose a kind.' }],
      });
    return HttpResponse.json(
      adHoc(body as unknown as AdHocQuery, auth.user.dataClasses.includes('analytics.pii')),
    );
  }),
  http.post('/api/v1/analytics/impact\\:query', async ({ request }) => {
    const auth = guard(request, true);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (isString(body['annotation_id'])) {
      const target = body['annotation_id'];
      const found = mockProduct.annotations.find((a) => a.id === target);
      if (!found) return notFound();
      // A change the caller may not see has no readouts (D2).
      if (found.restricted) return HttpResponse.json({ items: [] });
      const keys = Array.isArray(body['metric_keys'])
        ? body['metric_keys'].filter(isString)
        : [ACTIVATION];
      for (const key of keys) {
        const metric = mockProduct.metrics.find((m) => m.key === key);
        if (!metric) return notFound();
        if (metric.status !== 'certified')
          return problem(409, 'conflict', 'Only certified metrics get readouts', {
            reason: 'metric_not_certified',
          });
      }
      return HttpResponse.json({ items: keys.map((k) => readoutFor(target, k)) });
    }
    const metric = body['metric_key'];
    const from = Date.parse(String(body['from']));
    const to = Date.parse(String(body['to']));
    if (!isString(metric) || Number.isNaN(from) || Number.isNaN(to))
      return problem(422, 'validation_failed', 'Invalid body');
    const inRange = mockProduct.annotations.filter((a) => {
      const at = Date.parse(a.at);
      return !a.archived_at && at >= from && at < to;
    });
    const visible = inRange.filter((a) => !a.restricted);
    const hidden = inRange.filter((a) => a.restricted);
    return HttpResponse.json({
      items: ranked(visible.map((a) => readoutFor(a.id, metric))),
      ...(hidden.length > 0
        ? {
            restricted: hidden.map((a) => ({
              annotation_id: a.id,
              kind: a.kind,
              at: a.at,
              label: 'Restricted change',
              restricted: true,
            })),
          }
        : {}),
    });
  }),
  http.get('/api/v1/analytics/annotations', ({ request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const q = new URL(request.url).searchParams;
    const from = q.get('from');
    const to = q.get('to');
    const items = mockProduct.annotations
      .filter(
        (a) =>
          !a.archived_at &&
          (!from || Date.parse(a.at) >= Date.parse(from)) &&
          (!to || Date.parse(a.at) < Date.parse(to)) &&
          (!q.get('kind') || a.kind === q.get('kind')) &&
          (!q.get('ref') || a.ref === q.get('ref')) &&
          (!q.get('namespace') || !a.namespace || a.namespace === q.get('namespace')),
      )
      .sort((a, b) => Date.parse(a.at) - Date.parse(b.at) || a.id.localeCompare(b.id));
    if (q.get('order') === 'desc') items.reverse();
    // Keyset by `(at, id)`: the cursor is the last row's id, the page the rows after it.
    const limit = Math.min(Number(q.get('limit') ?? 50) || 50, 200);
    const cursor = q.get('cursor');
    const start = cursor ? items.findIndex((a) => a.id === cursor) + 1 : 0;
    const page = items.slice(start, start + limit);
    const last = page[page.length - 1];
    return HttpResponse.json({
      items: page,
      next_cursor: last && start + limit < items.length ? last.id : null,
    });
  }),
  http.post('/api/v1/analytics/annotations', async ({ request }) => {
    const auth = guard(request, true);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const label = body['label'];
    const kind = body['kind'];
    const at = body['at'];
    if (!isString(label) || label.trim() === '' || label.length > 200)
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [{ pointer: '/label', code: 'invalid', message: 'Use 1 to 200 characters.' }],
      });
    if (!isString(kind) || !isString(at)) return problem(422, 'validation_failed', 'Invalid body');
    const endsAt = body['ends_at'];
    if (isString(endsAt) && Date.parse(endsAt) <= Date.parse(at))
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [
          { pointer: '/ends_at', code: 'invalid', message: 'The end must be after the start.' },
        ],
      });
    mockProduct.writes.push({
      method: 'POST',
      path: '/api/v1/analytics/annotations',
      body,
      idempotencyKey: request.headers.get('Idempotency-Key'),
    });
    const made: Annotation = {
      id: id(850 + mockProduct.annotations.length),
      kind: kind as Annotation['kind'],
      at,
      scope: {},
      label: label.trim(),
      source: 'manual',
      origin: 'manual',
      created_by: auth.user.user.id,
      created_at: new Date().toISOString(),
      restricted: false,
      ...(isString(endsAt) ? { ends_at: endsAt } : {}),
      ...(isString(body['ref']) ? { ref: body['ref'] } : {}),
      ...(isString(body['namespace']) ? { namespace: body['namespace'] } : {}),
    };
    mockProduct.annotations.push(made);
    return HttpResponse.json(made, {
      status: 201,
      headers: { Location: `/api/v1/analytics/annotations/${made.id}` },
    });
  }),
  http.get<{ id: string }>('/api/v1/analytics/annotations/:id', ({ params, request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const found = mockProduct.annotations.find((a) => a.id === params.id);
    return found ? HttpResponse.json(found) : notFound();
  }),
  http.post<{ id: string }>(
    '/api/v1/analytics/annotations/:id\\:archive',
    ({ params, request }) => {
      const auth = guard(request, true);
      if (auth instanceof Response) return auth;
      const found = mockProduct.annotations.find((a) => a.id === params.id);
      if (!found) return notFound();
      if (found.source === 'auto') return problem(403, 'forbidden', 'Automatic annotations stay');
      if (roleOf(auth) !== 'admin' && found.created_by !== auth.user.user.id)
        return problem(403, 'forbidden');
      mockProduct.writes.push({
        method: 'POST',
        path: `/api/v1/analytics/annotations/${found.id}:archive`,
        body: undefined,
      });
      found.archived_at = new Date().toISOString();
      return HttpResponse.json(found);
    },
  ),
  http.get('/api/v1/product/dashboards', ({ request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const archived = new URL(request.url).searchParams.get('archived') === 'true';
    return HttpResponse.json({
      items: mockProduct.dashboards
        .filter((d) => Boolean(d.archived_at) === archived)
        .sort((a, b) => a.name.localeCompare(b.name)),
      default_slug: mockProduct.defaultSlug,
    });
  }),
  http.get<{ slug: string }>('/api/v1/product/dashboards/:slug', ({ params, request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const found = mockProduct.dashboards.find((d) => d.slug === params.slug);
    return found
      ? HttpResponse.json(found, { headers: { ETag: `"${String(found.version)}"` } })
      : notFound();
  }),
  http.get('/api/v1/product/insights', ({ request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const archived = new URL(request.url).searchParams.get('archived') === 'true';
    return HttpResponse.json({
      items: mockProduct.insights
        .filter((i) => Boolean(i.archived_at) === archived)
        .sort((a, b) => a.name.localeCompare(b.name)),
    });
  }),
  http.post('/api/v1/product/insights', async ({ request }) => {
    const auth = guard(request, true);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const { name, kind, namespace, query } = body;
    if (!isString(name) || name.trim() === '' || name.length > 120)
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [{ pointer: '/name', code: 'invalid', message: 'Use 1 to 120 characters.' }],
      });
    if (
      (kind !== 'funnel' && kind !== 'retention' && kind !== 'trend' && kind !== 'breakdown') ||
      !isString(namespace) ||
      !object(query)
    )
      return problem(422, 'validation_failed', 'Invalid body');
    if (query['kind'] !== kind)
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [
          { pointer: '/query/kind', code: 'invalid', message: 'The query must match the kind.' },
        ],
      });
    mockProduct.writes.push({ method: 'POST', path: '/api/v1/product/insights', body });
    const made = {
      ...insight(1, kind, name.trim(), query as unknown as AdHocQuery),
      id: id(650 + mockProduct.insights.length),
      namespace,
      owner_id: auth.user.user.id,
      created_by: auth.user.user.id,
      updated_by: auth.user.user.id,
    } satisfies SavedInsight;
    mockProduct.insights.push(made);
    return HttpResponse.json(made, {
      status: 201,
      headers: { Location: `/api/v1/product/insights/${made.id}`, ETag: '"1"' },
    });
  }),
  http.patch<{ id: string }>('/api/v1/product/insights/:id', async ({ params, request }) => {
    const auth = guard(request, true);
    if (auth instanceof Response) return auth;
    const found = mockProduct.insights.find((i) => i.id === params.id);
    if (!found) return notFound();
    const body = await jsonBody(request.clone());
    if (body instanceof Response) return body;
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected === undefined) return problem(428, 'precondition_required', 'Send If-Match');
    if (expected !== found.version) return versionConflict(found);
    if (roleOf(auth) !== 'admin' && found.owner_id !== auth.user.user.id)
      return problem(403, 'forbidden');
    if ('name' in body && (!isString(body['name']) || body['name'].trim() === ''))
      return problem(422, 'validation_failed', 'Invalid body', {
        errors: [{ pointer: '/name', code: 'invalid', message: 'Use 1 to 120 characters.' }],
      });
    mockProduct.writes.push({
      method: 'PATCH',
      path: `/api/v1/product/insights/${found.id}`,
      body,
      ifMatch: request.headers.get('If-Match'),
    });
    if (isString(body['name'])) found.name = body['name'].trim();
    if (object(body['query'])) found.query = body['query'] as never;
    found.version += 1;
    found.updated_at = new Date().toISOString();
    return HttpResponse.json(found, { headers: { ETag: `"${String(found.version)}"` } });
  }),
  http.get<{ id: string }>('/api/v1/product/insights/:id', ({ params, request }) => {
    const auth = guard(request, false);
    if (auth instanceof Response) return auth;
    const found = mockProduct.insights.find((i) => i.id === params.id);
    return found
      ? HttpResponse.json(found, { headers: { ETag: `"${String(found.version)}"` } })
      : notFound();
  }),
  ...workspaceHandlers,
  ...healthHandlers,
];
