import type { Checklist, Experiment, ExperimentResults, ResultSnapshot } from './ab-types';

/*
 * Fixtures of the A/B Tests mock (DT10b B3). They follow the generated API types, so a change to
 * the server's DTOs breaks them at compile time. Fictional data only: the people are the mock
 * users, the tasks, meetings and notes are the mockup's invented set, the properties use
 * `.example` hosts. Names, never ids, are what the screens show.
 */

const MAYA = { id: '0192f3a0-0000-7000-8000-000000000001', name: 'Maya Lind' };
const TOM = { id: '0192f3a0-0000-7000-8000-000000000002', name: 'Tom Becker' };

const T0 = '2026-10-06T08:00:00Z';
const id = (n: number): string => `0192f3a0-0000-7000-8000-0000000a${String(n).padStart(4, '0')}`;

/** One fixture: the experiment, its results and its launch checklist. */
export interface AbFixture {
  experiment: Experiment;
  results: ExperimentResults;
  checklist: Checklist;
}

const variant = (key: string, name: string, control: boolean) => ({
  description: '',
  id: id(key.charCodeAt(0)),
  is_control: control,
  key,
  name,
  preview_url: '',
  qa_checked_at: null,
  weight: 0.5,
});

interface ExperimentInit {
  n: number;
  title: string;
  status: Experiment['status'];
  hypothesis: string;
  task: { key: string; title: string; status: string };
  owner?: { id: string; name: string };
  property?: { id: number; slug: string; name: string } | null;
  variants?: Experiment['variants'];
  metrics?: Experiment['metrics'];
  links?: Experiment['links'];
  extra?: Partial<Experiment>;
}

const metric = (
  name: string,
  role: 'primary' | 'secondary' | 'guardrail',
  key: string | null = null,
): Experiment['metrics'][number] => ({
  direction: role === 'guardrail' ? 'decrease' : 'increase',
  free_text: key === null,
  id: id(900 + name.length),
  key,
  name,
  role,
});

function experiment(i: ExperimentInit): Experiment {
  return {
    ai_drafted: false,
    alpha: 0.05,
    analysis_mode: 'fixed',
    auto_stop_on_breach: false,
    coverage: 1,
    created_at: T0,
    cuped: false,
    environment: 'production',
    hypothesis: i.hypothesis,
    id: id(i.n),
    key: `AB-${String(i.n)}`,
    links: i.links ?? [],
    max_duration_days: 42,
    metrics: i.metrics ?? [],
    number: i.n,
    origin_task: i.task,
    overlap_ok: false,
    owner: i.owner ?? MAYA,
    phase: 1,
    planned_units_per_arm: null,
    power: 0.8,
    price_change: false,
    property: i.property === undefined ? { id: 1, slug: 'www', name: 'www.example' } : i.property,
    results_mode: 'automatic',
    starts_after: [],
    status: i.status,
    sticky_bucketing: true,
    surface: 'web',
    title: i.title,
    unit_type: 'visitor',
    updated_at: '2026-10-19T09:00:00Z',
    url: `/ab/AB-${String(i.n)}`,
    variants: i.variants ?? [variant('A', 'Control', true), variant('B', 'Variant', false)],
    version: 3,
    ...i.extra,
  };
}

const arm = (key: string, units: number, mean: number) => ({ variant_key: key, units, mean });

function snapshot(
  n: number,
  kind: ResultSnapshot['kind'],
  grade: boolean,
  metrics: ResultSnapshot['stats']['metrics'],
  at = '2026-10-19T08:00:00Z',
): ResultSnapshot {
  const primary = metrics.find((m) => m.role === 'primary');
  const cmp = primary?.comparisons[0];
  return {
    computed_at: at,
    decision_grade: grade,
    id: id(500 + n),
    kind,
    phase: 1,
    srm_p: 0.43,
    stats: {
      label: kind === 'manual' ? 'Manual results' : grade ? 'Decision-grade' : 'Interim',
      metrics,
      primary:
        primary && cmp && cmp.lift != null && cmp.ci_low != null && cmp.ci_high != null
          ? {
              ci_high: cmp.ci_high,
              ci_low: cmp.ci_low,
              lift: cmp.lift,
              metric: primary.metric,
              p_value: cmp.p_value ?? 0.5,
              variant_key: cmp.variant_key,
              verdict: cmp.verdict ?? 'interim',
            }
          : null,
    },
  };
}

const series = (a: number[], b: number[]): ExperimentResults['series'] => {
  const days = (xs: number[]) =>
    xs.map((units, d) => ({ date: `2026-10-${String(6 + d).padStart(2, '0')}`, units }));
  return [
    { variant_key: 'A', points: days(a) },
    { variant_key: 'B', points: days(b) },
  ];
};

const health = (over: Partial<NonNullable<ExperimentResults['health']>> = {}) => ({
  arms: [
    { variant_key: 'A', units: 4812 },
    { variant_key: 'B', units: 4790 },
  ],
  as_of: '2026-10-19T08:00:00Z',
  crossover_units: 0,
  end_date_passed: false,
  exposure_gap: false,
  exposures: 'ok' as const,
  plan_reached: false,
  planned_units_per_arm: 7200,
  progress: 0.67,
  srm: { alert: false, p: 0.43, p_min: 0.31 },
  ...over,
});

const guardrails: ResultSnapshot['stats']['metrics'] = [
  {
    metric: 'Downgrade requests',
    role: 'guardrail',
    arms: [arm('A', 4812, 0.0004), arm('B', 4790, 0.0006)],
    comparisons: [{ status: 'ok', variant_key: 'B', guardrail: 'pass', lift: 0.5 }],
  },
  {
    metric: 'Refunds within 14 days',
    role: 'guardrail',
    arms: [arm('A', 4812, 0), arm('B', 4790, 0.0002)],
    comparisons: [{ status: 'ok', variant_key: 'B', guardrail: 'pass' }],
  },
];

const checkoutMetrics = (lift: number, lo: number, hi: number, verdict?: string) =>
  ({
    metric: 'Checkout started per pricing visitor',
    role: 'primary' as const,
    arms: [arm('A', 4812, 0.0407), arm('B', 4790, 0.0461)],
    comparisons: [
      {
        status: 'ok',
        variant_key: 'B',
        lift,
        ci_low: lo,
        ci_high: hi,
        p_value: 0.1,
        ...(verdict ? { verdict } : {}),
      },
    ],
  }) satisfies ResultSnapshot['stats']['metrics'][number];

const emptyChecklist: Checklist = { ready: false, items: [] };

const task = (key: string, title: string, status = 'In progress') => ({ key, title, status });

/** The fixture set: two running tests, a draft, one in review, two decided, one stopped. */
export function initialAbFixtures(): AbFixture[] {
  const ab14 = experiment({
    n: 14,
    title: 'Pricing page: annual billing as the default',
    status: 'running',
    hypothesis:
      'If /pricing shows annual billing first, more visitors start checkout because the per-month price looks lower, without more downgrade requests.',
    task: task('T-218', 'Test annual billing as the pricing default'),
    variants: [
      variant('A', 'Monthly default (control)', true),
      variant('B', 'Annual default', false),
    ],
    metrics: [
      metric('Checkout started per pricing visitor', 'primary', 'checkout_started'),
      metric('Downgrade requests', 'guardrail'),
      metric('Refunds within 14 days', 'guardrail'),
    ],
    property: { id: 1, slug: 'www', name: '/pricing' },
    links: [
      { direction: 'out', key: 'M-41', kind: 'discussed_in', title: 'Pricing review' },
      {
        direction: 'out',
        key: 'N-2',
        kind: 'attached',
        title: 'Pricing page: annual-first hypothesis',
      },
      { direction: 'out', key: 'T-224', kind: 'follow_up', title: 'Extend AB-14 to 21 days' },
    ],
    extra: {
      started_at: T0,
      start_at: T0,
      end_at: '2026-10-20T08:00:00Z',
      planned_units_per_arm: 7200,
      owner: MAYA,
    },
  });
  const ab13 = experiment({
    n: 13,
    title: 'Onboarding: reports before repo connect',
    status: 'running',
    hypothesis:
      'If new workspaces see generated reports before granting repo access, more of them reach a first session within 7 days.',
    task: task('T-199', 'Show reports before repo connect'),
    owner: TOM,
    property: { id: 2, slug: 'app', name: 'app.example' },
    metrics: [metric('First session within 7 days', 'primary', 'first_session_7d')],
    extra: {
      started_at: '2026-10-07T08:00:00Z',
      end_at: '2026-10-28T08:00:00Z',
      planned_units_per_arm: 2400,
      surface: 'product',
    },
  });
  const ab15 = experiment({
    n: 15,
    title: 'Trial length: 14 vs 30 days',
    status: 'draft',
    hypothesis: 'If the trial runs 30 days, more teams connect a second repo before it ends.',
    task: task('T-231', 'Trial length experiment', 'To do'),
    owner: TOM,
    property: { id: 2, slug: 'app', name: 'app.example' },
    extra: { surface: 'product', review_state: null },
  });
  const ab16 = experiment({
    n: 16,
    title: 'Checkout: wallet buttons first',
    status: 'review',
    hypothesis: 'If wallet buttons come first, fewer visitors leave the checkout page.',
    task: task('T-233', 'Wallet buttons on checkout', 'To do'),
    extra: { review_state: 'pending' },
  });
  const ab12 = experiment({
    n: 12,
    title: 'Signup form: social login first',
    status: 'decided',
    hypothesis: 'If social login comes first, more visitors finish the signup form.',
    task: task('T-190', 'Social login on signup', 'Done'),
    variants: [variant('A', 'Email first (control)', true), variant('B', 'Social first', false)],
    metrics: [metric('Signup completed per visitor', 'primary', 'signup_completed')],
    extra: {
      started_at: '2026-09-15T08:00:00Z',
      end_at: '2026-09-29T08:00:00Z',
      stopped_at: '2026-09-29T08:00:00Z',
      decision: {
        decided_at: '2026-09-30T10:00:00Z',
        decided_by: MAYA,
        id: id(700),
        meeting_ref: 'M-38',
        outcome: 'ship',
        rationale:
          'Decision-grade gain with no guardrail movement. Ship B and remove the flag next sprint.',
        replanned_after_view: false,
        variant_key: 'B',
        verdict: 'significant_positive',
      },
    },
    links: [{ direction: 'out', key: 'M-38', kind: 'discussed_in', title: 'Growth sync' }],
  });
  const ab11 = experiment({
    n: 11,
    title: 'Docs sidebar: collapsed by default',
    status: 'decided',
    hypothesis: 'If the sidebar starts collapsed, more readers reach the second page.',
    task: task('T-175', 'Docs sidebar default', 'Done'),
    owner: TOM,
    metrics: [metric('Second page views per visitor', 'primary', 'docs_second_page')],
    extra: {
      started_at: '2026-09-01T08:00:00Z',
      stopped_at: '2026-09-14T08:00:00Z',
      decision: {
        decided_at: '2026-09-15T10:00:00Z',
        decided_by: TOM,
        id: id(701),
        outcome: 'rollback',
        rationale: 'No measurable change; keep the open sidebar.',
        replanned_after_view: false,
      },
    },
  });
  const ab10 = experiment({
    n: 10,
    title: 'Changelog banner on login',
    status: 'stopped',
    hypothesis: 'If the login page shows the changelog, more users open the release notes.',
    task: task('T-160', 'Changelog banner', 'Done'),
    metrics: [metric('Banner click-through', 'primary', 'banner_ctr')],
    extra: {
      started_at: '2026-08-20T08:00:00Z',
      stopped_at: '2026-09-01T08:00:00Z',
      stop_reason: 'business',
    },
  });

  const results14: ExperimentResults = {
    alerts: [],
    health: health(),
    health_at: '2026-10-19T08:00:00Z',
    series: series([820, 905, 940, 1010, 1137], [812, 899, 951, 1002, 1126]),
    snapshots: [
      snapshot(14, 'scheduled', false, [checkoutMetrics(0.133, -0.02, 0.31), ...guardrails]),
    ],
  };
  const results13: ExperimentResults = {
    alerts: [{ id: id(800), kind: 'srm', opened_at: '2026-10-18T08:00:00Z' }],
    health: health({
      arms: [
        { variant_key: 'A', units: 2100 },
        { variant_key: 'B', units: 1650 },
      ],
      planned_units_per_arm: 2400,
      progress: 0.69,
      srm: { alert: true, p: 0.0004, p_min: 0.0004 },
    }),
    health_at: '2026-10-19T08:00:00Z',
    series: series([300, 410, 420, 480, 490], [250, 330, 340, 360, 370]),
    snapshots: [],
  };
  const results12: ExperimentResults = {
    alerts: [],
    health: health({ plan_reached: true, progress: 1, is_final: true }),
    series: series([700, 720, 760], [710, 740, 790]),
    snapshots: [
      snapshot(
        12,
        'decision_grade',
        true,
        [
          {
            metric: 'Signup completed per visitor',
            role: 'primary',
            arms: [arm('A', 7200, 0.121), arm('B', 7200, 0.139)],
            comparisons: [
              {
                status: 'ok',
                variant_key: 'B',
                lift: 0.149,
                ci_low: 0.04,
                ci_high: 0.26,
                p_value: 0.008,
                verdict: 'significant_positive',
              },
            ],
          },
        ],
        '2026-09-29T08:00:00Z',
      ),
    ],
  };

  const draftChecklist: Checklist = {
    ready: false,
    items: [
      { key: 'hypothesis', label: 'Hypothesis written', state: 'done', detail: '' },
      { key: 'metrics', label: 'Primary metric and guardrail chosen', state: 'done', detail: '' },
      {
        key: 'plan',
        label: 'Sample size and end date planned',
        state: 'missing',
        detail: 'Use the power calculator.',
      },
      {
        key: 'dependency',
        label: 'Waits until AB-13 concludes on Oct 28',
        state: 'warning',
        detail: '',
      },
    ],
  };

  return [
    {
      experiment: ab16,
      results: { alerts: [], series: [], snapshots: [] },
      checklist: {
        ready: true,
        items: [{ key: 'hypothesis', label: 'Hypothesis written', state: 'done', detail: '' }],
      },
    },
    {
      experiment: ab15,
      results: { alerts: [], series: [], snapshots: [] },
      checklist: draftChecklist,
    },
    { experiment: ab14, results: results14, checklist: emptyChecklist },
    { experiment: ab13, results: results13, checklist: emptyChecklist },
    { experiment: ab12, results: results12, checklist: emptyChecklist },
    {
      experiment: ab11,
      results: { alerts: [], series: [], snapshots: [] },
      checklist: emptyChecklist,
    },
    {
      experiment: ab10,
      results: { alerts: [], series: [], snapshots: [] },
      checklist: emptyChecklist,
    },
  ];
}
