import { CAMPAIGN_PEOPLE } from './campaigns-fixtures';

/*
 * The measurement data of the Campaigns mock (CM3b G1): what the CM3a read contract answers for the mockup's
 * fictional campaigns. A fixture holds only the inputs the server would read from analytics and
 * the CRM (the goal's current value, the funnel counts, the coverage, the lead list); pacing,
 * views, cost per stage and the readout windows are worked out by `campaigns-measure.ts` from
 * these and the campaign itself, the way the server derives them. Fictional people and companies,
 * `.example` domains, no real data.
 *
 * Covered on purpose:
 * - MC-1: live, with pacing, a funnel with cost per stage and every lead basis (one retracted);
 * - MC-2: live, coverage unknown (consented events fewer than all), a breached guardrail;
 * - MC-3: observational goal (`not attributed`) with a pre/post impact;
 * - MC-4: planned, the goal is unmeasured (`not_launched`);
 * - MC-5: paused five days with a weekly curve, the analytics read `unavailable`;
 * - MC-6: measuring, the 30-day readout taken, later windows open;
 * - MC-8: closed with a verdict that waived the later windows.
 */

export interface MeasureMoney {
  amount_minor: number;
  currency: string;
}

export type MeasureModel = 'sourced' | 'influenced' | 'last_non_direct';

export interface MeasureEvidence {
  text: string | null;
  url: string | null;
  quote: string | null;
}

export interface MeasureBasis {
  basis: 'touch' | 'self_reported' | 'event_import' | 'code' | 'manual';
  evidence: MeasureEvidence | null;
  /** A user id; `null` for a system basis. */
  created_by: string | null;
  at: string;
  retracted_at: string | null;
  retract_reason: string | null;
}

export interface MeasureLead {
  person_key: string;
  name: string;
  company: { key: string; name: string } | null;
  bases: MeasureBasis[];
  models: MeasureModel[];
  first_touch_at: string | null;
  last_touch_at: string | null;
  touch_count: number;
}

export interface MeasureAlias {
  answer: string;
  created_at: string;
  created_by: string;
}

export interface MeasureUnmapped {
  answer: string;
  count: number;
  first_seen: string;
  last_seen: string;
}

export interface MeasureImpact {
  estimate: number | null;
  ci_low: number | null;
  ci_high: number | null;
  status: string;
  flags: string[];
  metric_version: number | null;
}

export interface MeasureMetric {
  metric_key: string;
  name: string;
  version: number;
  current: number | null;
  baseline: number | null;
  /** Guardrails only. */
  tolerance_pct?: number;
  breached?: boolean;
}

/** What analytics and the CRM would tell the server about one campaign. */
export interface MeasureFixture {
  /** The goal's measured value; `null` is an analytics read that fails (`unavailable`). */
  current: number | null;
  /** The goal's model when it is not the campaign goal's own (an observational goal). */
  goalModel?: 'first' | 'influenced' | 'last_non_direct' | 'observational';
  pausedDays: number;
  curve: 'linear' | 'weekly';
  reach: number | null;
  engagement: number | null;
  qualified: number;
  pipeline: MeasureMoney[];
  won: number;
  wonAmount: MeasureMoney[];
  /** Sessions per tracked link code. */
  sessions: Record<string, number>;
  noCrmPerson: number;
  coverage: {
    attributed_here: number;
    attributed_elsewhere: number;
    converted_no_tracked_touch: number;
    all_conversions: number;
    by_consented: number;
    reconcilable: boolean;
    label: string | null;
  };
  impact: MeasureImpact | null;
  secondary: MeasureMetric[];
  guardrails: MeasureMetric[];
}

export interface MeasureReadout {
  id: string;
  kind: 'human' | 'waiver';
  window: string;
  /** A user id. */
  author: string;
  taken_at: string;
  text: unknown;
  numbers: Record<string, unknown> | null;
  data_through: string | null;
  draft_verdict: Record<string, unknown> | null;
  waiver: { at: string; by: string; reason: string } | null;
}

export interface MeasureState {
  fixtures: Map<string, MeasureFixture>;
  leads: Map<string, MeasureLead[]>;
  aliases: Map<string, MeasureAlias[]>;
  unmapped: MeasureUnmapped[];
  /** Taken or waived windows by campaign key and window key. */
  readouts: Map<string, Map<string, MeasureReadout>>;
  nextReadout: number;
}

/** The CRM people a lead can be linked to by hand (`person_key`); `P-899` was erased. */
export const MEASURE_PEOPLE: Readonly<Record<string, { name: string; erased?: true }>> = {
  'P-801': { name: 'Dana Whitfield' },
  'P-802': { name: 'Ravi Menon' },
  'P-803': { name: 'Lena Fischer' },
  'P-804': { name: 'Tomas Novak' },
  'P-805': { name: 'Ines Duarte' },
  'P-806': { name: 'Omar Haddad' },
  'P-807': { name: 'Sara Kim' },
  'P-808': { name: 'Jonas Lindqvist' },
  'P-809': { name: 'Priyanka Shah' },
  'P-810': { name: 'Wen Zhao' },
  'P-899': { name: 'Erased person', erased: true },
};

const COMPANIES = {
  'C-801': 'Northwind Labs',
  'C-802': 'Orbit Works',
  'C-803': 'Lumen Systems',
  'C-804': 'Harbor Analytics',
} as const;

const company = (key: keyof typeof COMPANIES): { key: string; name: string } => ({
  key,
  name: COMPANIES[key],
});

const usd = (dollars: number): MeasureMoney => ({ amount_minor: dollars * 100, currency: 'USD' });

const touch = (at: string): MeasureBasis => ({
  basis: 'touch',
  evidence: null,
  created_by: null,
  at,
  retracted_at: null,
  retract_reason: null,
});

const evidenceBasis = (
  basis: MeasureBasis['basis'],
  at: string,
  by: string | null,
  evidence: Partial<MeasureEvidence>,
): MeasureBasis => ({
  basis,
  evidence: { text: null, url: null, quote: null, ...evidence },
  created_by: by,
  at,
  retracted_at: null,
  retract_reason: null,
});

const lead = (
  key: string,
  models: MeasureModel[],
  bases: MeasureBasis[],
  extra: Partial<MeasureLead> = {},
): MeasureLead => ({
  person_key: key,
  name: MEASURE_PEOPLE[key]?.name ?? 'Unknown person',
  company: null,
  bases,
  models,
  first_touch_at: null,
  last_touch_at: null,
  touch_count: 0,
  ...extra,
});

const withTouches = (first: string, last: string, count: number): Partial<MeasureLead> => ({
  first_touch_at: first,
  last_touch_at: last,
  touch_count: count,
});

/** A campaign without measurement data (a new draft): zeros and nothing else. */
export const emptyMeasureFixture = (): MeasureFixture => ({
  current: 0,
  pausedDays: 0,
  curve: 'linear',
  reach: 0,
  engagement: 0,
  qualified: 0,
  pipeline: [],
  won: 0,
  wonAmount: [],
  sessions: {},
  noCrmPerson: 0,
  coverage: {
    attributed_here: 0,
    attributed_elsewhere: 0,
    converted_no_tracked_touch: 0,
    all_conversions: 0,
    by_consented: 0,
    reconcilable: true,
    label: null,
  },
  impact: null,
  secondary: [],
  guardrails: [],
});

const nf = CAMPAIGN_PEOPLE.nf.id;
const sr = CAMPAIGN_PEOPLE.sr.id;

const numbersOf = (
  goal: { metric_key: string; current: number; target: number },
  spend: MeasureMoney[],
): Record<string, unknown> => ({
  goal,
  pacing: null,
  funnel: null,
  views: null,
  coverage: null,
  spend,
  secondary: [],
  guardrails: [],
  metric_versions: {
    goal: { metric_key: goal.metric_key, version: 1 },
    secondary: [],
    guardrails: [],
  },
});

/** A fresh state: the tests and the dev server start from here. */
export function buildMeasureState(): MeasureState {
  const fixtures = new Map<string, MeasureFixture>([
    [
      'MC-1',
      {
        ...emptyMeasureFixture(),
        current: 25,
        reach: 12400,
        engagement: 640,
        qualified: 6,
        pipeline: [usd(30000)],
        won: 1,
        wonAmount: [usd(9000)],
        sessions: { 'cn-rev': 2300, 'rw-rev': 1100, 'dd-1': 260 },
        noCrmPerson: 2,
        coverage: {
          attributed_here: 25,
          attributed_elsewhere: 9,
          converted_no_tracked_touch: 14,
          all_conversions: 61,
          by_consented: 48,
          reconcilable: true,
          label: null,
        },
        secondary: [
          { metric_key: 'MET-3', name: 'Signups', version: 2, current: 3.1, baseline: 2.4 },
        ],
        guardrails: [
          {
            metric_key: 'MET-5',
            name: 'Workspaces with a report generated',
            version: 1,
            current: 4.2,
            baseline: 4.4,
            tolerance_pct: 10,
            breached: false,
          },
        ],
      },
    ],
    [
      'MC-2',
      {
        ...emptyMeasureFixture(),
        current: 9,
        reach: 5200,
        engagement: 310,
        qualified: 3,
        pipeline: [usd(12000)],
        sessions: { 'li-a': 1800, 'li-b': 1500, 'li-c': 900 },
        coverage: {
          attributed_here: 9,
          attributed_elsewhere: 4,
          converted_no_tracked_touch: 22,
          all_conversions: 40,
          by_consented: 21,
          reconcilable: false,
          label: 'coverage unknown',
        },
        guardrails: [
          {
            metric_key: 'MET-5',
            name: 'Workspaces with a report generated',
            version: 1,
            current: 3.6,
            baseline: 4.4,
            tolerance_pct: 10,
            breached: true,
          },
        ],
      },
    ],
    [
      'MC-3',
      {
        ...emptyMeasureFixture(),
        current: 180,
        goalModel: 'observational',
        reach: 8100,
        engagement: 900,
        qualified: 12,
        pipeline: [usd(20000)],
        sessions: { 'wb-em1': 2100, 'wb-li': 1400, 'wb-sp': 600 },
        coverage: {
          attributed_here: 0,
          attributed_elsewhere: 0,
          converted_no_tracked_touch: 0,
          all_conversions: 180,
          by_consented: 150,
          reconcilable: true,
          label: null,
        },
        impact: {
          estimate: 42,
          ci_low: 18,
          ci_high: 66,
          status: 'ok',
          flags: ['confounded'],
          metric_version: 1,
        },
      },
    ],
    ['MC-4', emptyMeasureFixture()],
    [
      'MC-5',
      {
        ...emptyMeasureFixture(),
        current: null,
        pausedDays: 5,
        curve: 'weekly',
        reach: 700,
        engagement: null,
        sessions: { 'co-s1': 700 },
      },
    ],
    [
      'MC-6',
      {
        ...emptyMeasureFixture(),
        current: 138,
        reach: 18000,
        engagement: 4300,
        qualified: 40,
        pipeline: [usd(64000)],
        won: 6,
        wonAmount: [usd(21000)],
        sessions: { 'lr-em': 9800, 'lr-ch': 6100 },
        coverage: {
          attributed_here: 138,
          attributed_elsewhere: 21,
          converted_no_tracked_touch: 52,
          all_conversions: 260,
          by_consented: 244,
          reconcilable: true,
          label: null,
        },
      },
    ],
    [
      'MC-7',
      {
        ...emptyMeasureFixture(),
        current: 8,
        reach: 2600,
        engagement: 120,
        qualified: 1,
        sessions: { 'rd-pp': 2600 },
      },
    ],
    [
      'MC-8',
      {
        ...emptyMeasureFixture(),
        current: 97,
        reach: 9000,
        engagement: 2100,
        qualified: 9,
        pipeline: [usd(11000)],
        won: 2,
        wonAmount: [usd(3600)],
        sessions: { 'bl-1': 9000 },
      },
    ],
  ]);

  const leads = new Map<string, MeasureLead[]>([
    [
      'MC-1',
      [
        lead(
          'P-801',
          ['sourced', 'influenced', 'last_non_direct'],
          [touch('2026-10-05T09:00:00Z')],
          { company: company('C-801'), ...withTouches('2026-10-05', '2026-10-14', 3) },
        ),
        lead('P-802', ['influenced'], [touch('2026-10-09T09:00:00Z')], {
          company: company('C-802'),
          ...withTouches('2026-10-09', '2026-10-09', 1),
        }),
        lead('P-803', ['sourced', 'influenced'], [touch('2026-10-07T09:00:00Z')], {
          company: company('C-803'),
          ...withTouches('2026-10-07', '2026-10-16', 2),
        }),
        lead('P-804', ['influenced', 'last_non_direct'], [touch('2026-10-11T09:00:00Z')], {
          ...withTouches('2026-10-11', '2026-10-18', 2),
        }),
        lead(
          'P-805',
          [],
          [
            evidenceBasis('self_reported', '2026-10-13T09:00:00Z', null, {
              text: 'Heard about it in the Commit Notes review',
            }),
          ],
        ),
        lead(
          'P-806',
          [],
          [
            evidenceBasis('manual', '2026-10-15T09:00:00Z', nf, {
              text: 'Met at the dev tools meetup',
            }),
          ],
          { company: company('C-804') },
        ),
        lead(
          'P-807',
          [],
          [evidenceBasis('code', '2026-10-17T09:00:00Z', null, { text: 'Link code cn-rev' })],
        ),
        lead(
          'P-808',
          [],
          [
            {
              ...evidenceBasis('manual', '2026-10-10T09:00:00Z', nf, { text: 'Test form entry' }),
              retracted_at: '2026-10-20T10:00:00Z',
              retract_reason: 'Internal test submission from a colleague',
            },
          ],
        ),
      ],
    ],
    [
      'MC-2',
      [
        lead(
          'P-809',
          ['sourced', 'influenced', 'last_non_direct'],
          [touch('2026-10-10T09:00:00Z')],
          { company: company('C-804'), ...withTouches('2026-10-10', '2026-10-12', 2) },
        ),
        lead('P-810', ['influenced'], [touch('2026-10-14T09:00:00Z')], {
          ...withTouches('2026-10-14', '2026-10-14', 1),
        }),
      ],
    ],
    [
      'MC-8',
      [
        lead(
          'P-801',
          ['sourced', 'influenced', 'last_non_direct'],
          [touch('2026-08-20T09:00:00Z')],
          withTouches('2026-08-20', '2026-09-02', 4),
        ),
      ],
    ],
  ]);

  const aliases = new Map<string, MeasureAlias[]>([
    [
      'MC-1',
      [
        { answer: 'commit notes', created_at: '2026-10-02T09:00:00Z', created_by: sr },
        { answer: 'a dev tools newsletter', created_at: '2026-10-12T09:00:00Z', created_by: nf },
      ],
    ],
    ['MC-2', [{ answer: 'linkedin ad', created_at: '2026-10-07T09:00:00Z', created_by: sr }]],
  ]);

  const unmapped: MeasureUnmapped[] = [
    {
      answer: 'a podcast i listen to',
      count: 4,
      first_seen: '2026-10-14T09:00:00Z',
      last_seen: '2026-10-21T16:00:00Z',
    },
    {
      answer: 'refactor weekly',
      count: 2,
      first_seen: '2026-10-16T09:00:00Z',
      last_seen: '2026-10-19T11:00:00Z',
    },
    {
      answer: 'a friend',
      count: 7,
      first_seen: '2026-10-05T09:00:00Z',
      last_seen: '2026-10-22T08:00:00Z',
    },
  ];

  const readouts = new Map<string, Map<string, MeasureReadout>>([
    [
      'MC-6',
      new Map([
        [
          'launch_30',
          {
            id: '0198c00a-0000-7000-8000-000000000001',
            kind: 'human',
            window: 'launch_30',
            author: nf,
            taken_at: '2026-10-15T09:00:00Z',
            text: {
              markdown:
                'Goal met: 138 workspaces against 120 planned. Email drove 54% of generations.',
            },
            numbers: numbersOf({ metric_key: 'MET-5', current: 138, target: 120 }, [usd(3650)]),
            data_through: '2026-10-15T00:00:00Z',
            draft_verdict: null,
            waiver: null,
          },
        ],
      ]),
    ],
    [
      'MC-8',
      new Map<string, MeasureReadout>([
        [
          'launch_30',
          {
            id: '0198c00a-0000-7000-8000-000000000002',
            kind: 'human',
            window: 'launch_30',
            author: sr,
            taken_at: '2026-09-17T09:00:00Z',
            text: { markdown: 'Goal met: 97 signups against 80. Post 2 brought 58% of them.' },
            numbers: numbersOf({ metric_key: 'MET-3', current: 97, target: 80 }, [usd(640)]),
            data_through: '2026-09-17T00:00:00Z',
            draft_verdict: null,
            waiver: null,
          },
        ],
        ...(['launch_90', 'stop_30', 'stop_90'] as const).map(
          (window, i): [string, MeasureReadout] => [
            window,
            {
              id: `0198c00a-0000-7000-8000-00000000001${String(i)}`,
              kind: 'waiver',
              window,
              author: sr,
              taken_at: '2026-10-07T12:00:00Z',
              text: null,
              numbers: null,
              data_through: null,
              draft_verdict: null,
              waiver: {
                at: '2026-10-07T12:00:00Z',
                by: sr,
                reason: 'Goal met by a wide margin; the owner did not need the later windows',
              },
            },
          ],
        ),
      ]),
    ],
  ]);

  return { fixtures, leads, aliases, unmapped, readouts, nextReadout: 100 };
}
