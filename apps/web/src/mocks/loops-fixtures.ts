/*
 * The Loops mock's fixtures (AG7b D15): the mockup's loops L-1 to L-8 in the shapes of the v0
 * API (event triggers become cron, L-6 is a `sandbox` draft of the unavailable template), their
 * runs, outputs and the two templates as the server describes them. Fictional people and data,
 * `.example` domains only. Times are written as the mockup's dates and turned into "minutes
 * before the mockup's now" so the runs stay inside the 7-day window whenever the mock starts.
 */

export type FixtureOwner = 'maya' | 'tom' | 'ines' | 'omar' | 'lena';
export type FixtureClass = 'workflow' | 'agent' | 'sandbox';
export type FixtureRunStatus =
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'needs_review'
  | 'failed'
  | 'skipped'
  | 'cancelled'
  | 'timed_out'
  | 'test';

export interface FixtureOutput {
  kind: 'entity_create' | 'entity_patch' | 'draft' | 'outbound_action' | 'alert' | 'run_report';
  tool: string | null;
  target?: string;
  proposal?: string;
  confidence?: number;
  state: 'applied' | 'pending' | 'accepted' | 'rejected' | 'recorded';
}

export interface FixtureRun {
  /** The mockup's timestamp, `YYYY-MM-DDTHH:MM`; the run was queued then. */
  at: string;
  status: FixtureRunStatus;
  summary: string | null;
  /** Seconds from start to finish. */
  took: number;
  thread?: string;
  errorClass?: 'timeout' | 'executor_error' | 'limit_exceeded';
  errorMessage?: string;
  outputs?: FixtureOutput[];
  /** Input and output tokens, summed. */
  tokens?: number;
}

export interface FixtureLoop {
  number: number;
  name: string;
  owner: FixtureOwner;
  status: 'draft' | 'active' | 'paused';
  class: FixtureClass;
  template?: string;
  /** A cron pattern and its zone; `null` runs only when started. */
  cron: [cron: string, zone: string] | null;
  instructions: string;
  reads: {
    integrations?: string[];
    internet?: { search: boolean; fetch: boolean };
  };
  writes: string[];
  output: { policy: 'direct' | 'direct_above' | 'review'; min_confidence?: number };
  task?: string;
  /** Manual pause: when and why. */
  paused?: { at: string; reason: string };
  /** The newest run first, as the mockup lists them. */
  runs: FixtureRun[];
  /** Older ordinary runs added to reach the mockup's 7-day figure: how many, seconds, tokens. */
  filler?: { count: number; took: number; tokens: number };
  /** Days since creation, for the list order (the newest loop is listed first). */
  createdDaysAgo: number;
}

/** The mockup's "now": the loops are built so that this instant maps to the clock. */
export const MOCKUP_NOW = '2026-10-20T13:30';

/** Minutes between a mockup timestamp and the mockup's now (positive is the past). */
export function minutesBeforeNow(at: string): number {
  return Math.round((Date.parse(`${MOCKUP_NOW}:00Z`) - Date.parse(`${at}:00Z`)) / 60_000);
}

export const FIXTURE_LOOPS: readonly FixtureLoop[] = [
  {
    number: 1,
    name: 'Enrich new CRM companies',
    owner: 'maya',
    status: 'active',
    class: 'agent',
    cron: ['0 * * * *', 'UTC'],
    instructions:
      'For each new company, find employee count, the seats they would need, their use cases (from job posts and their site), industry, regions and languages. Fill empty CRM profile fields only. Cite a source for every value. Below 80% confidence, queue the field for review instead of writing it.',
    reads: { internet: { search: true, fetch: true } },
    writes: ['crm.update_company'],
    output: { policy: 'direct_above', min_confidence: 0.8 },
    createdDaysAgo: 23,
    filler: { count: 9, took: 160, tokens: 6000 },
    runs: [
      {
        at: '2026-10-20T09:14',
        status: 'needs_review',
        summary: '[[C-kestrel|Kestrel Robotics]]: 4 fields written, 1 waiting for review',
        took: 132,
        tokens: 7000,
        outputs: [
          {
            kind: 'entity_patch',
            tool: 'crm.update_company',
            target: 'C-kestrel',
            state: 'applied',
            confidence: 0.91,
          },
          {
            kind: 'entity_patch',
            tool: 'crm.update_company',
            target: 'C-kestrel',
            proposal: 'PC-14',
            state: 'pending',
            confidence: 0.64,
          },
        ],
      },
      {
        at: '2026-10-19T17:02',
        status: 'succeeded',
        summary: '[[C-driftwood|Driftwood CMS]]: 5 fields written',
        took: 171,
        tokens: 7000,
        outputs: [
          {
            kind: 'entity_patch',
            tool: 'crm.update_company',
            target: 'C-driftwood',
            state: 'applied',
            confidence: 0.93,
          },
        ],
      },
      {
        at: '2026-10-18T11:40',
        status: 'needs_review',
        summary: '[[C-tessellate|Tessellate AI]]: 3 fields written, 2 waiting for review',
        took: 185,
        tokens: 8000,
        outputs: [
          {
            kind: 'entity_patch',
            tool: 'crm.update_company',
            target: 'C-tessellate',
            proposal: 'PC-15',
            state: 'pending',
            confidence: 0.72,
          },
          {
            kind: 'entity_patch',
            tool: 'crm.update_company',
            target: 'C-tessellate',
            proposal: 'PC-16',
            state: 'pending',
            confidence: 0.7,
          },
        ],
      },
      {
        at: '2026-10-17T08:20',
        status: 'failed',
        summary: null,
        took: 48,
        tokens: 1000,
        errorClass: 'executor_error',
        errorMessage: 'The agent hit a rate limit mid-run and could not be resumed.',
      },
      {
        at: '2026-10-16T14:31',
        status: 'succeeded',
        summary: 'Copperline Systems (site visitor): matched, not added to the CRM',
        took: 99,
        tokens: 7000,
      },
    ],
  },
  {
    number: 2,
    name: 'Enrich paying customers',
    owner: 'maya',
    status: 'active',
    class: 'agent',
    cron: ['23 2 * * *', 'UTC'],
    instructions:
      'Enrich new Stripe customers and refresh any whose firmographics are older than 90 days: industry, employee range, HQ country, funding stage, tech stack. Write to the revenue customer profile so segments and churn by industry stay current. Skip free email domains.',
    reads: { internet: { search: true, fetch: false } },
    writes: ['revenue.update_customer'],
    output: { policy: 'direct' },
    createdDaysAgo: 24,
    filler: { count: 4, took: 320, tokens: 5000 },
    runs: [
      {
        at: '2026-10-20T02:23',
        status: 'succeeded',
        summary: '6 new Stripe customers enriched, 11 refreshed',
        took: 348,
        tokens: 5200,
      },
      {
        at: '2026-10-19T02:23',
        status: 'succeeded',
        summary: '2 new, 9 refreshed',
        took: 242,
        tokens: 4600,
      },
      {
        at: '2026-10-18T02:23',
        status: 'succeeded',
        summary: '1 new, 14 refreshed; 1 skipped (gmail.example)',
        took: 390,
        tokens: 5400,
      },
    ],
  },
  {
    number: 3,
    name: 'Weekly pipeline digest',
    owner: 'tom',
    status: 'active',
    class: 'agent',
    cron: ['0 8 * * 1', 'UTC'],
    instructions:
      'Read CRM stage changes, overdue next actions, and new web or product signals from the last 7 days. Post the digest as a note under Customers and mention the owner of every overdue item.',
    reads: {},
    writes: ['notes.create'],
    output: { policy: 'direct' },
    task: 'T-193',
    createdDaysAgo: 25,
    runs: [
      {
        at: '2026-10-19T08:00',
        status: 'succeeded',
        summary: 'Digest posted; 2 overdue follow-ups flagged',
        took: 362,
        tokens: 9100,
        outputs: [{ kind: 'entity_create', tool: 'notes.create', target: 'N-2', state: 'applied' }],
      },
      {
        at: '2026-10-12T08:00',
        status: 'succeeded',
        summary: 'Digest posted; [[C-halcyon|Halcyon Pay]] moved to Demo',
        took: 340,
        tokens: 8800,
      },
      {
        at: '2026-10-05T08:00',
        status: 'succeeded',
        summary: 'First run',
        took: 431,
        tokens: 9900,
      },
    ],
  },
  {
    number: 4,
    name: 'Changelog posts for LinkedIn and X',
    owner: 'maya',
    status: 'active',
    class: 'agent',
    cron: ['0 11 * * 2', 'UTC'],
    instructions:
      'Read the PRs merged to acme-app and acme-cli since the last run and the tasks they close. Pick the one or two changes a customer would notice. Draft one LinkedIn post and one X post in our voice: plain, specific, no hype, no emoji. Link the changelog.',
    reads: {},
    writes: ['notes.create'],
    output: { policy: 'review' },
    createdDaysAgo: 26,
    runs: [
      {
        at: '2026-10-20T11:00',
        status: 'needs_review',
        summary: '2 drafts waiting for approval',
        took: 185,
        tokens: 11_000,
        outputs: [
          { kind: 'outbound_action', tool: 'notes.create', proposal: 'PC-17', state: 'pending' },
          { kind: 'outbound_action', tool: 'notes.create', proposal: 'PC-18', state: 'pending' },
        ],
      },
      {
        at: '2026-10-13T11:00',
        status: 'succeeded',
        summary: '2 drafts; LinkedIn approved, X edited then approved',
        took: 200,
        tokens: 10_400,
      },
      {
        at: '2026-10-06T11:00',
        status: 'succeeded',
        summary: '2 drafts approved; the LinkedIn post reached 14k impressions',
        took: 178,
        tokens: 9700,
      },
    ],
  },
  {
    number: 5,
    name: 'Follow-up drafts after customer calls',
    owner: 'tom',
    status: 'active',
    class: 'agent',
    cron: ['*/30 * * * *', 'UTC'],
    instructions:
      'Draft a follow-up email to the external attendees: thank them, recap the decisions, and list our action items with dates. Nothing else. Put the draft on the meeting record for the call owner.',
    reads: {},
    writes: ['meetings.attach_draft'],
    output: { policy: 'review' },
    createdDaysAgo: 27,
    runs: [
      {
        at: '2026-10-16T16:45',
        status: 'succeeded',
        summary: '[[M-40|Northwind: pilot week 3 check-in]]: draft approved and sent by Tom',
        took: 70,
        tokens: 3600,
      },
      {
        at: '2026-10-15T14:52',
        status: 'succeeded',
        summary: '[[M-39|Halcyon Pay: product demo]]: draft edited and sent',
        took: 62,
        tokens: 3300,
      },
      {
        at: '2026-10-08T16:26',
        status: 'succeeded',
        summary: '[[M-35|Quillstack: pilot kickoff]]: draft sent',
        took: 58,
        tokens: 3100,
      },
    ],
  },
  {
    number: 6,
    name: 'Triage production errors',
    owner: 'omar',
    status: 'draft',
    class: 'sandbox',
    template: 'triage_production_errors@1',
    cron: ['0 * * * *', 'UTC'],
    instructions:
      'Run the triage-errors skill on new production errors from Acme error tracking. For each error with a clear cause, write the fix with a regression test, open a draft PR, and create a task linked to it.',
    reads: { integrations: ['acme'] },
    writes: ['tasks.create'],
    output: { policy: 'review' },
    createdDaysAgo: 28,
    runs: [],
  },
  {
    number: 7,
    name: 'Experiment watch',
    owner: 'lena',
    status: 'active',
    class: 'agent',
    cron: ['0 9 * * *', 'UTC'],
    instructions:
      'For every running A/B test, check sample progress against the plan, the guardrails, and the end date. Post to Home when a test reaches its end date or a guardrail moves. Never recommend calling a test early.',
    reads: {},
    writes: ['inbox.raise_alert'],
    output: { policy: 'direct' },
    createdDaysAgo: 29,
    filler: { count: 4, took: 72, tokens: 2500 },
    runs: [
      {
        at: '2026-10-20T09:00',
        status: 'succeeded',
        summary:
          '[[AB-14|Pricing page: annual billing as the default]] reached its end date at 67% of the sample; posted to Home',
        took: 82,
        tokens: 2800,
      },
      {
        at: '2026-10-19T09:00',
        status: 'succeeded',
        summary:
          '[[AB-13|Onboarding: reports before repo connect]] on track: 82% of the sample, guardrail flat',
        took: 70,
        tokens: 2600,
      },
      {
        at: '2026-10-18T09:00',
        status: 'succeeded',
        summary: 'No changes',
        took: 55,
        tokens: 2100,
      },
    ],
  },
  {
    number: 8,
    name: 'Revenue movement alerts',
    owner: 'maya',
    status: 'paused',
    class: 'agent',
    cron: ['0 * * * *', 'UTC'],
    instructions:
      'When a customer churns or contracts by more than $200 MRR, look up their product usage, recent meetings and support history, write a short note on the likely cause, and create a task for the account owner.',
    reads: {},
    writes: ['tasks.create', 'notes.create'],
    output: { policy: 'direct' },
    paused: {
      at: '2026-10-13T09:00',
      reason: 'It fired on annual renewals that only moved the billing date.',
    },
    createdDaysAgo: 30,
    runs: [
      {
        at: '2026-10-12T10:04',
        status: 'succeeded',
        summary:
          'Orchard Mobile churned (-$540): usage fell 80% in September; task created for Tom',
        took: 150,
        tokens: 6000,
      },
      {
        at: '2026-10-08T09:15',
        status: 'succeeded',
        summary: 'Sable Analytics contracted (-$240): 4 seats removed after a team reorg',
        took: 108,
        tokens: 5200,
      },
    ],
  },
];

/** What a template says about itself, as `GET /loop-templates` returns it. */
export interface FixtureTemplate {
  id: string;
  rev: number;
  name: string;
  description: string;
  class: FixtureClass;
  available: boolean;
  available_in: string | null;
  missing: string[];
  trigger: {
    kind: 'cron';
    cron: string;
    timezone: string;
    catch_up: 'none';
    precondition?: string;
  };
  reads: {
    integrations: string[];
    internet: { search: boolean; fetch: boolean };
  };
  writes: string[];
  output: { policy: 'direct' | 'review' };
  task_mode: 'suggest' | 'create';
  inputs: {
    name: string;
    type: 'string' | 'integer' | 'boolean';
    required: boolean;
    default: unknown;
    min: number | null;
    max: number | null;
    description: string;
  }[];
}

export const FIXTURE_TEMPLATES: readonly FixtureTemplate[] = [
  {
    id: 'triage_production_errors',
    rev: 1,
    name: 'Triage production errors',
    description:
      'Every hour, checks Acme for new production errors and, when there are any, starts a Claude Code session that triages them' +
      (__WRAPT_CORE__ ? '.' : ' and suggests tasks.'),
    class: 'sandbox',
    available: false,
    available_in: 'Phase 2, with the Acme connection and sandbox threads',
    missing: ['integration acme', 'sandbox host'],
    trigger: {
      kind: 'cron',
      cron: '0 * * * *',
      timezone: 'UTC',
      catch_up: 'none',
      precondition: 'new_production_issues',
    },
    reads: {
      integrations: ['acme'],
      internet: { search: false, fetch: false },
    },
    writes: ['tasks.create'],
    output: { policy: 'review' },
    task_mode: 'suggest',
    inputs: [],
  },
  // The digest is a page of Notes.
  ...(__WRAPT_CORE__
    ? []
    : ([
        {
          id: 'weekly_digest',
          rev: 1,
          name: 'Weekly work digest',
          description:
            'Every Monday morning, writes a note that lists the tasks and notes that changed in the past week.',
          class: 'workflow',
          available: true,
          available_in: null,
          missing: [],
          trigger: { kind: 'cron', cron: '0 8 * * 1', timezone: 'UTC', catch_up: 'none' },
          reads: {
            integrations: [],
            internet: { search: false, fetch: false },
          },
          writes: ['notes.create'],
          output: { policy: 'direct' },
          task_mode: 'suggest',
          inputs: [
            {
              name: 'space',
              type: 'string',
              required: true,
              default: null,
              min: null,
              max: null,
              description: 'The id of the Notes space the digest note is created in.',
            },
            {
              name: 'parent',
              type: 'string',
              required: false,
              default: null,
              min: null,
              max: null,
              description: 'An optional parent page for the digest note.',
            },
            {
              name: 'period_days',
              type: 'integer',
              required: false,
              default: 7,
              min: 1,
              max: 90,
              description: 'How many days back the digest looks.',
            },
          ],
        },
      ] as const satisfies readonly FixtureTemplate[])),
];

/** What `GET /loops/plugin-tools` returns (PL8-4): one fictional service plugin. */
export const FIXTURE_PLUGIN_TOOLS = {
  held_classes: ['revenue'],
  groups: [
    {
      plugin: 'acme-sync',
      name: 'Acme Sync',
      tools: [
        {
          name: 'acme-sync.status',
          title: 'Sync status',
          description: 'Reads the state of the last sync.',
          access: 'read',
          scopes: ['plugins:read'],
          data_classes: [],
        },
        {
          name: 'acme-sync.run',
          title: 'Run a sync',
          description: 'Starts a sync.',
          access: 'write',
          scopes: ['plugins:write'],
          data_classes: [],
        },
        {
          name: 'acme-sync.export_contacts',
          title: 'Export contacts',
          description: 'Exports the contacts the plugin holds.',
          access: 'read',
          scopes: ['plugins:read'],
          data_classes: ['crm.pii'],
        },
      ],
    },
  ],
} as const;
