import { MOCK_USERS } from './fixtures';

/*
 * Fictional campaigns for the Campaigns mock (CM2 W1), modelled on the mockup's `CAMPAIGNS`
 * (`mockup/campaigns.js`): MC-1 to MC-8 in every status the screens show, the people of the mock
 * workspace, the metric catalog the goals pick from, and the eleven type templates. The shapes
 * follow the REST DTOs of the CM1 contract; a mock may not import a module's types, so the little
 * it needs is declared here. Fictional data only, `.example` domains.
 */

export const MOCK_CAMPAIGN_CURRENCY = 'USD';

export interface FixturePerson {
  id: string;
  name: string;
  handle: string;
}

const maya = required(MOCK_USERS[0]).user;
const tom = required(MOCK_USERS[1]).user;

/** The mockup's `nf` is the signed-in mock user; `tb` is Tom Becker of the mock directory. */
export const CAMPAIGN_PEOPLE = {
  nf: { id: maya.id, name: maya.display_name, handle: maya.handle },
  tb: { id: tom.id, name: tom.display_name, handle: tom.handle },
  sr: { id: '0192f3a0-0000-7000-8000-0000000000a1', name: 'Sofia Reyes', handle: '@sreyes' },
  mo: { id: '0192f3a0-0000-7000-8000-0000000000a2', name: 'Maya Ortiz', handle: '@mortiz' },
  pr: { id: '0192f3a0-0000-7000-8000-0000000000a3', name: 'Priya Rao', handle: '@prao' },
} as const satisfies Record<string, FixturePerson>;
export type PersonKey = keyof typeof CAMPAIGN_PEOPLE;

function required<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('Missing mock user');
  return value;
}

/** The metric catalog the goals pick from (`MET-n`, the mockup's `CP_METRICS`). */
export const CAMPAIGN_METRICS: Readonly<Record<string, string>> = {
  'MET-3': 'Signups',
  'MET-4': 'Signups, qualified',
  'MET-5': 'Workspaces with a report generated',
  'MET-7': 'Pilot requests',
  'MET-9': 'Demos booked',
  'MET-12': 'Webinar registrations',
  'MET-14': 'Meetings booked',
};

export type FixtureStatus =
  'draft' | 'planned' | 'live' | 'paused' | 'stopped' | 'completed' | 'measuring' | 'closed';

export interface FixtureSpend {
  date: string;
  amount_minor: number;
  channel: string;
  note: string;
}

export interface FixtureTask {
  key: string;
  title: string;
  status: 'suggested' | 'backlog' | 'todo' | 'doing' | 'review' | 'done';
  owner: PersonKey | null;
  due: string | null;
}

/** A tracked link as the mockup lists it: `[title, source, medium, placement, term, code]`. */
export interface FixtureLink {
  source: string;
  medium: string;
  placement: string;
  term: string | null;
  code: string;
  destination: string;
}

export interface FixtureGoal {
  metric_key: string;
  target: number;
  due_date: string;
  window_days: 30 | 90;
  set_at: string;
}

export interface FixtureCampaign {
  number: number;
  name: string;
  slug: string;
  type: string;
  status: FixtureStatus;
  owner: PersonKey;
  team: PersonKey[];
  start: string;
  end: string | null;
  /** Planned budget in minor units of USD. */
  budget: number | null;
  audience: string;
  channels: string[];
  description: string;
  goal: FixtureGoal | null;
  /** Earlier goal versions, oldest first, each with the reason it was replaced. */
  goalHistory?: (FixtureGoal & { reason: string })[];
  links: FixtureLink[];
  tasks: FixtureTask[];
  spend: FixtureSpend[];
  /** The page's "links and assets" list. */
  assets?: { url: string; title: string; kind: string }[];
  launched_at: string | null;
  paused_note?: string;
  stop?: { reason: string; note: string; by: PersonKey; at: string };
  stopped_at?: string;
  closed_at?: string;
  not_trackable_reason?: string;
  created_at: string;
  updated_at: string;
}

const spend = (date: string, dollars: number, channel: string, note: string): FixtureSpend => ({
  date,
  amount_minor: dollars * 100,
  channel,
  note,
});
const task = (
  key: string,
  title: string,
  status: FixtureTask['status'],
  owner: PersonKey | null,
  due: string | null,
): FixtureTask => ({ key, title, status, owner, due });
const link = (
  source: string,
  medium: string,
  placement: string,
  term: string | null,
  code: string,
  destination: string,
): FixtureLink => ({ source, medium, placement, term, code, destination });

export const FIXTURE_CAMPAIGNS: readonly FixtureCampaign[] = [
  {
    number: 1,
    name: 'Thought leadership: dev-tool bloggers',
    slug: 'thought-leadership-bloggers',
    type: 'thought_leadership',
    status: 'live',
    owner: 'sr',
    team: ['sr', 'nf'],
    start: '2026-09-28',
    end: '2026-12-18',
    budget: 150000,
    audience:
      'Engineering leads at companies with 20 to 200 developers who read independent dev-tool blogs',
    channels: ['Partner blogs', 'Newsletters', 'X'],
    description:
      'Five independent dev-tool bloggers get a 60-day trial of Acme and write what they honestly think. We do not ask for a positive review and we do not edit it.\n\nWhat we give: a trial workspace, a call with the product team and a tracked link. What we get: a public review, the reach of their audience and plain product feedback.\n\n1. Every partner has a tracked link, so signups are counted at the source.\n2. Feedback goes to tasks, for example [[T-199]].\n3. Follow up two weeks after each review.',
    goal: {
      metric_key: 'MET-4',
      target: 60,
      due_date: '2026-12-18',
      window_days: 90,
      set_at: '2026-09-25T09:00:00Z',
    },
    links: [
      link(
        'commitnotes',
        'partner',
        'review',
        'coding-agents',
        'cn-rev',
        'https://acme.example/trial',
      ),
      link(
        'refactorweekly',
        'partner',
        'review',
        'coding-agents',
        'rw-rev',
        'https://acme.example/trial',
      ),
      link('devdigest', 'newsletter', 'mention', 'reports', 'dd-1', 'https://acme.example/reports'),
    ],
    tasks: [
      task('T-190', 'Build a list of 20 dev-tool bloggers', 'done', 'sr', '2026-09-30'),
      task('T-191', 'Send trial access to the two new bloggers', 'doing', 'sr', '2026-10-24'),
      task('T-192', 'Write the follow-up brief for Commit Notes', 'todo', 'nf', '2026-10-27'),
    ],
    spend: [
      spend('2026-10-02', 180, 'Partner blogs', 'Trial workspaces and tooling'),
      spend('2026-10-12', 240, 'Newsletters', 'Newsletter mention, Dev Digest'),
    ],
    assets: [
      { url: 'https://docs.acme.example/briefs/bloggers', title: 'Partner brief', kind: 'brief' },
    ],
    launched_at: '2026-09-28T08:00:00Z',
    created_at: '2026-09-22T10:00:00Z',
    updated_at: '2026-10-19T15:00:00Z',
  },
  {
    number: 2,
    name: 'LinkedIn ads: pilot program',
    slug: 'linkedin-pilot-ads',
    type: 'paid_ads',
    status: 'live',
    owner: 'sr',
    team: ['sr', 'tb'],
    start: '2026-10-06',
    end: '2026-11-20',
    budget: 600000,
    audience: 'Heads of engineering at software companies with 50 to 500 developers',
    channels: ['LinkedIn'],
    description:
      'Three LinkedIn ad variants aimed at heads of engineering. The goal is pilot requests, not clicks. Spend is capped at $6,000.\n\nThe pricing page test [[AB-14]] runs at the same time, so read both together. Planned in [[T-184]].',
    goal: {
      metric_key: 'MET-7',
      target: 24,
      due_date: '2026-11-20',
      window_days: 30,
      set_at: '2026-10-04T09:00:00Z',
    },
    links: [
      link('linkedin', 'paid', 'ad-a', 'pilot', 'li-a', 'https://acme.example/pilot'),
      link('linkedin', 'paid', 'ad-b', 'pilot', 'li-b', 'https://acme.example/pilot'),
      link('linkedin', 'paid', 'ad-c', 'pilot', 'li-c', 'https://acme.example/pilot'),
    ],
    tasks: [
      task('T-184', 'Write 4 ad variants', 'done', 'sr', '2026-10-05'),
      task('T-193', 'Pause the two weakest ad variants', 'doing', 'sr', '2026-10-22'),
      task('T-194', 'Review cost per lead weekly', 'todo', 'tb', '2026-10-28'),
    ],
    spend: [
      spend('2026-10-08', 900, 'LinkedIn', 'Week 1'),
      spend('2026-10-15', 980, 'LinkedIn', 'Week 2'),
      spend('2026-10-19', 900, 'LinkedIn', 'Week 3 so far'),
    ],
    launched_at: '2026-10-06T08:00:00Z',
    created_at: '2026-10-01T10:00:00Z',
    updated_at: '2026-10-19T12:00:00Z',
  },
  {
    number: 3,
    name: 'Webinar: Reports without spreadsheets',
    slug: 'webinar-reports',
    type: 'webinar',
    status: 'live',
    owner: 'sr',
    team: ['sr', 'pr', 'nf'],
    start: '2026-10-12',
    end: '2026-11-05',
    budget: 250000,
    audience: 'Operations managers and analysts who report by hand',
    channels: ['Email', 'LinkedIn', 'Landing page'],
    description:
      'A 45 minute live session on building reports that update themselves, with a demo and Q&A. Registrations land in the CRM; Driftwood CMS was the first company to register.\n\nPlan and run of show: [[N-8]]. Page and emails: [[T-207]]. Decided in [[M-41]].',
    goal: {
      metric_key: 'MET-12',
      target: 300,
      due_date: '2026-11-05',
      window_days: 30,
      set_at: '2026-10-14T09:00:00Z',
    },
    goalHistory: [
      {
        metric_key: 'MET-12',
        target: 250,
        due_date: '2026-11-05',
        window_days: 30,
        set_at: '2026-10-09T09:00:00Z',
        reason: 'Replaced after the speaker network confirmed more reach',
      },
    ],
    links: [
      link('email', 'email', 'launch', 'webinar', 'wb-em1', 'https://acme.example/webinar'),
      link('linkedin', 'social', 'post', 'webinar', 'wb-li', 'https://acme.example/webinar'),
      link('speakers', 'partner', 'speaker', 'webinar', 'wb-sp', 'https://acme.example/webinar'),
    ],
    tasks: [
      task('T-207', 'Build the landing page', 'done', 'sr', '2026-10-19'),
      task('T-208', 'Send reminder email 2 (3 days before)', 'todo', 'sr', '2026-10-26'),
      task('T-209', 'Publish the replay and slides', 'backlog', 'pr', '2026-11-02'),
    ],
    spend: [
      spend('2026-10-12', 500, 'LinkedIn', 'Promoted post'),
      spend('2026-10-16', 400, 'Email', 'Newsletter sponsorship'),
    ],
    launched_at: '2026-10-12T08:00:00Z',
    created_at: '2026-10-08T10:00:00Z',
    updated_at: '2026-10-20T11:00:00Z',
  },
  {
    number: 4,
    name: 'Berlin meetup: reporting night',
    slug: 'berlin-meetup-agents-night',
    type: 'event',
    status: 'planned',
    owner: 'tb',
    team: ['tb', 'sr'],
    start: '2026-11-12',
    end: '2026-11-13',
    budget: 320000,
    audience: 'Berlin engineering leaders and agent builders',
    channels: ['Meetup.example', 'Email'],
    description:
      'An evening talk and demo night for the Berlin community. Registration opens on Oct 30, attendees are imported into the CRM after the event.',
    goal: {
      metric_key: 'MET-9',
      target: 12,
      due_date: '2026-12-12',
      window_days: 30,
      set_at: '2026-10-16T09:00:00Z',
    },
    links: [link('meetup', 'event', 'page', 'berlin', 'be-mu', 'https://acme.example/berlin')],
    tasks: [
      task('T-210', 'Confirm the venue and catering', 'doing', 'tb', '2026-10-28'),
      task('T-211', 'Open registration page', 'todo', 'sr', '2026-10-30'),
    ],
    spend: [],
    launched_at: null,
    created_at: '2026-10-14T10:00:00Z',
    updated_at: '2026-10-16T14:00:00Z',
  },
  {
    number: 5,
    name: 'Cold outreach: engineering managers',
    slug: 'cold-outreach-managers',
    type: 'outreach',
    status: 'paused',
    owner: 'tb',
    team: ['tb'],
    start: '2026-10-01',
    end: '2026-12-01',
    budget: 120000,
    audience: 'Engineering managers at fintech and logistics companies',
    channels: ['Email sequence', 'LinkedIn'],
    description:
      'A 4-step email and LinkedIn sequence to engineering managers. Replies were below target, so the sequence is paused for a rewrite.',
    goal: {
      metric_key: 'MET-14',
      target: 15,
      due_date: '2026-12-01',
      window_days: 90,
      set_at: '2026-09-29T09:00:00Z',
    },
    links: [link('outreach', 'email', 'step1', 'managers', 'co-s1', 'https://acme.example/demo')],
    tasks: [task('T-212', 'Rewrite the 4-step sequence', 'doing', 'tb', '2026-10-25')],
    spend: [spend('2026-10-06', 340, 'Email sequence', 'Sequencing tool seats')],
    paused_note: 'Paused Oct 14 by Tom Becker while the sequence is rewritten after low replies.',
    launched_at: '2026-10-01T08:00:00Z',
    created_at: '2026-09-27T10:00:00Z',
    updated_at: '2026-10-14T16:00:00Z',
  },
  {
    number: 6,
    name: 'Launch: report generation',
    slug: 'launch-report-generation',
    type: 'launch',
    status: 'measuring',
    owner: 'nf',
    team: ['nf', 'mo', 'pr', 'sr'],
    start: '2026-09-15',
    end: '2026-10-13',
    budget: 400000,
    audience: 'New and existing workspaces',
    channels: ['Changelog', 'Email', 'Social'],
    description:
      'Launch of report generation to every workspace, with a changelog post, an email and social posts. The holdout in [[AB-13]] shows the effect of generation on activation.',
    goal: {
      metric_key: 'MET-5',
      target: 120,
      due_date: '2026-10-13',
      window_days: 30,
      set_at: '2026-09-12T09:00:00Z',
    },
    links: [
      link('email', 'email', 'launch', 'reports', 'lr-em', 'https://acme.example/generation'),
      link('changelog', 'owned', 'post', 'reports', 'lr-ch', 'https://acme.example/changelog'),
    ],
    tasks: [task('T-213', 'Write the 30-day readout', 'doing', 'nf', '2026-10-22')],
    spend: [
      spend('2026-09-16', 1800, 'Social', 'Promoted posts'),
      spend('2026-09-20', 1850, 'Email', 'List rental and design'),
    ],
    launched_at: '2026-09-15T08:00:00Z',
    stopped_at: '2026-10-13T17:00:00Z',
    created_at: '2026-09-10T10:00:00Z',
    updated_at: '2026-10-15T10:00:00Z',
  },
  {
    number: 7,
    name: 'Reddit ads test',
    slug: 'reddit-ads-test',
    type: 'paid_ads',
    status: 'stopped',
    owner: 'sr',
    team: ['sr'],
    start: '2026-09-28',
    end: '2026-11-10',
    budget: 200000,
    audience: 'Developers on programming subreddits',
    channels: ['Reddit'],
    description:
      'A small test of promoted posts on programming subreddits. Cost per lead reached $155 against a $40 target, so we stopped it after three weeks.',
    goal: {
      metric_key: 'MET-4',
      target: 20,
      due_date: '2026-11-10',
      window_days: 30,
      set_at: '2026-09-26T09:00:00Z',
    },
    links: [link('reddit', 'paid', 'promoted', 'agents', 'rd-pp', 'https://acme.example/trial')],
    tasks: [task('T-214', 'Export the ad results for the readout', 'todo', 'sr', '2026-10-23')],
    spend: [
      spend('2026-10-03', 900, 'Reddit', 'Promoted posts, week 1'),
      spend('2026-10-12', 960, 'Reddit', 'Promoted posts, weeks 2 and 3'),
    ],
    stop: {
      reason: 'not_performing',
      note: 'CPL 4x target after 3 weeks',
      by: 'sr',
      at: '2026-10-19T13:00:00Z',
    },
    launched_at: '2026-09-28T08:00:00Z',
    stopped_at: '2026-10-19T13:00:00Z',
    created_at: '2026-09-24T10:00:00Z',
    updated_at: '2026-10-19T13:00:00Z',
  },
  {
    number: 8,
    name: 'Blog series: why reports go stale',
    slug: 'blog-why-reports-go-stale',
    type: 'content',
    status: 'closed',
    owner: 'sr',
    team: ['sr', 'mo'],
    start: '2026-08-17',
    end: '2026-09-30',
    budget: 80000,
    audience: 'Analysts and managers searching for reporting tools',
    channels: ['Blog', 'Newsletter'],
    description:
      'Three blog posts on why reports go stale, with one email each. Written from customer calls. Post 1 is [[T-190]].',
    goal: {
      metric_key: 'MET-3',
      target: 80,
      due_date: '2026-09-30',
      window_days: 30,
      set_at: '2026-08-14T09:00:00Z',
    },
    links: [link('blog', 'owned', 'post1', 'forget', 'bl-1', 'https://acme.example/blog/forget')],
    tasks: [task('T-190', 'Build a list of 20 dev-tool bloggers', 'done', 'sr', '2026-09-30')],
    spend: [spend('2026-09-05', 640, 'Blog', 'Editing and illustrations')],
    launched_at: '2026-08-17T08:00:00Z',
    stopped_at: '2026-09-30T17:00:00Z',
    closed_at: '2026-10-07T12:00:00Z',
    created_at: '2026-08-12T10:00:00Z',
    updated_at: '2026-10-07T12:00:00Z',
  },
];

// ---- templates ---------------------------------------------------------------------------

export interface FixtureTemplate {
  type: string;
  label: string;
  channels: string[];
  goal_metric: string;
  milestone_tasks: string[];
}

/** The mockup's eleven `CP_TYPES`: channels, the suggested goal metric and the starter tasks. */
export const FIXTURE_TEMPLATES: readonly FixtureTemplate[] = [
  {
    type: 'thought_leadership',
    label: 'Thought leadership',
    channels: ['Partner blogs', 'Newsletters'],
    goal_metric: 'MET-4',
    milestone_tasks: [
      'Build a list of 20 dev-tool bloggers',
      'Grant 60-day trial access to each partner',
      'Collect reviews and route feedback to tasks',
    ],
  },
  {
    type: 'paid_ads',
    label: 'Paid ads',
    channels: ['LinkedIn', 'Reddit'],
    goal_metric: 'MET-7',
    milestone_tasks: [
      'Write 4 ad variants',
      'Set up UTM links and conversion tracking',
      'Review cost per lead weekly',
    ],
  },
  {
    type: 'webinar',
    label: 'Webinar',
    channels: ['Email', 'LinkedIn', 'Landing page'],
    goal_metric: 'MET-12',
    milestone_tasks: [
      'Build the landing page',
      'Write 3 reminder emails',
      'Record and publish the replay',
    ],
  },
  {
    type: 'event',
    label: 'Event',
    channels: ['Meetup.example', 'Email'],
    goal_metric: 'MET-9',
    milestone_tasks: [
      'Book the venue',
      'Open registration',
      'Import the attendee list into the CRM',
    ],
  },
  {
    type: 'outreach',
    label: 'Outreach',
    channels: ['Email sequence', 'LinkedIn'],
    goal_metric: 'MET-14',
    milestone_tasks: [
      'Build the prospect list',
      'Write a 4-step sequence',
      'Review replies every Friday',
    ],
  },
  {
    type: 'content',
    label: 'Content',
    channels: ['Blog', 'Newsletter'],
    goal_metric: 'MET-3',
    milestone_tasks: ['Outline the series', 'Publish post 1', 'Add UTM links to every post'],
  },
  {
    type: 'partnership',
    label: 'Partnership',
    channels: ['Partner channel'],
    goal_metric: 'MET-4',
    milestone_tasks: [
      'Agree terms with the partner',
      'Create a partner landing page',
      'Share a co-marketing plan',
    ],
  },
  {
    type: 'pr',
    label: 'PR',
    channels: ['Press', 'Podcasts'],
    goal_metric: 'MET-3',
    milestone_tasks: ['Write the pitch', 'Send to 15 journalists', 'Track coverage'],
  },
  {
    type: 'launch',
    label: 'Launch',
    channels: ['Changelog', 'Email', 'Social'],
    goal_metric: 'MET-5',
    milestone_tasks: [
      'Write the launch post',
      'Brief support and sales',
      'Annotate the launch in Product Analytics',
    ],
  },
  {
    type: 'referral',
    label: 'Referral',
    channels: ['In-app', 'Email'],
    goal_metric: 'MET-4',
    milestone_tasks: [
      'Design the reward',
      'Add the invite link in the app',
      'Track referred signups',
    ],
  },
  {
    type: 'other',
    label: 'Other',
    channels: [],
    goal_metric: 'MET-4',
    milestone_tasks: ['Write the plan', 'Set up tracking', 'Review results'],
  },
];

// ---- partners (CM4) ----------------------------------------------------------------------

export interface FixturePartnerPerson {
  key: string;
  name: string;
  email: string;
}

/** The CRM people a partner can be created from (`person_key`) or found by email. */
export const PARTNER_DIRECTORY: readonly FixturePartnerPerson[] = [
  { key: 'P-31', name: 'Ravi Menon', email: 'ravi.menon@commitnotes.example' },
  { key: 'P-32', name: 'Lena Fischer', email: 'lena.fischer@refactorweekly.example' },
  { key: 'P-33', name: 'Marcus Cole', email: 'marcus.cole@agenticdev.example' },
  { key: 'P-34', name: 'Aiko Tanaka', email: 'aiko.tanaka@prclub.example' },
  { key: 'P-35', name: 'Omar Haddad', email: 'omar.haddad@stacknotes.example' },
  { key: 'P-40', name: 'Nora Quist', email: 'nora.quist@devbyte.example' },
  { key: 'P-41', name: 'Idris Bello', email: 'idris.bello@shiplog.example' },
];

/** The companies a partner can be tied to (`company_key`). */
export const PARTNER_COMPANIES: Readonly<Record<string, string>> = {
  'C-quillstack': 'Quillstack',
  'C-driftwood': 'Driftwood CMS',
};

export interface FixturePartner {
  person: string;
  outlet: string;
  outlet_url: string;
  company: string | null;
  stage: string;
  stage_since: string;
  access: {
    kind: string;
    granted_at: string;
    expires_at: string | null;
    length_days: number | null;
    workspace: string;
    note: string;
  } | null;
  deliverables: {
    kind: string;
    title: string;
    status: string;
    url: string | null;
    due: string | null;
    published_on: string | null;
  }[];
  reach: { audience: number; as_of: string; source: string } | null;
  fee: { amount_minor: number; currency: string } | null;
  value_given: { amount_minor: number; currency: string } | null;
  /** The code of an existing tracked link of the campaign. */
  link_code: string | null;
  visits: number | null;
  leads: number;
  lead_persons: { key: string | null; name: string }[];
  notes: string;
  feedback: { quote: string; source: string; task_key: string | null; at: string }[];
  events: { kind: string; at: string; detail: string; from: string | null; to: string | null }[];
  created_at: string;
}

type PartnerDefaults = Pick<
  FixturePartner,
  | 'company'
  | 'access'
  | 'deliverables'
  | 'reach'
  | 'fee'
  | 'value_given'
  | 'link_code'
  | 'visits'
  | 'leads'
  | 'lead_persons'
  | 'notes'
  | 'feedback'
>;

/** What a partner starts with; each fixture overrides what it has. */
const empty: PartnerDefaults = {
  company: null,
  access: null,
  deliverables: [],
  reach: null,
  fee: null,
  value_given: null,
  link_code: null,
  visits: null,
  leads: 0,
  lead_persons: [],
  notes: '',
  feedback: [],
};

const trial = (granted_at: string, expires_at: string, workspace: string) => ({
  kind: 'trial',
  granted_at,
  expires_at,
  length_days: 60,
  workspace,
  note: '',
});

/** The mockup's five bloggers of MC-1 (`mockup/campaigns.js`), by campaign number. */
export const FIXTURE_PARTNERS: Readonly<Record<number, readonly FixturePartner[]>> = {
  1: [
    {
      ...empty,
      person: 'P-31',
      outlet: 'Commit Notes',
      outlet_url: 'https://commitnotes.example',
      stage: 'followed_up',
      stage_since: '2026-10-19',
      access: trial('2026-10-05', '2026-12-04', 'Commit Notes trial'),
      deliverables: [
        {
          kind: 'review',
          title: 'Review post',
          status: 'published',
          url: 'https://commitnotes.example/reviews/acme',
          due: null,
          published_on: '2026-10-11',
        },
        {
          kind: 'post',
          title: 'Second post (asked)',
          status: 'planned',
          url: null,
          due: '2026-11-15',
          published_on: null,
        },
      ],
      reach: { audience: 12400, as_of: '2026-10-01', source: 'Newsletter subscriber count' },
      fee: { amount_minor: 30000, currency: 'USD' },
      value_given: { amount_minor: 48000, currency: 'USD' },
      link_code: 'cn-rev',
      visits: 1180,
      leads: 1,
      lead_persons: [{ key: 'P-12', name: 'Elena Petrova' }],
      notes: 'Prefers a call before writing. Follow up two weeks after the review.',
      feedback: [
        {
          quote: 'Onboarding asks for repo access before showing any value',
          source: 'Call, Oct 18',
          task_key: 'T-199',
          at: '2026-10-18T15:00:00Z',
        },
        {
          quote: 'Wanted export of generated reports to Markdown',
          source: 'Call, Oct 18',
          task_key: null,
          at: '2026-10-18T15:05:00Z',
        },
      ],
      events: [
        { kind: 'created', at: '2026-09-29T09:00:00Z', detail: '', from: null, to: 'researching' },
        {
          kind: 'stage',
          at: '2026-10-02T10:00:00Z',
          detail: 'Sent the first email',
          from: 'researching',
          to: 'contacted',
        },
        {
          kind: 'stage',
          at: '2026-10-03T11:00:00Z',
          detail: 'He answered the same day',
          from: 'contacted',
          to: 'replied',
        },
        {
          kind: 'access',
          at: '2026-10-05T09:30:00Z',
          detail: 'Trial, 60 days',
          from: null,
          to: null,
        },
        {
          kind: 'stage',
          at: '2026-10-05T09:30:00Z',
          detail: '',
          from: 'replied',
          to: 'access_granted',
        },
        {
          kind: 'stage',
          at: '2026-10-11T18:00:00Z',
          detail: 'Review is live',
          from: 'access_granted',
          to: 'review_published',
        },
        {
          kind: 'stage',
          at: '2026-10-19T14:00:00Z',
          detail: 'Moved after the call',
          from: 'review_published',
          to: 'followed_up',
        },
      ],
      created_at: '2026-09-29T09:00:00Z',
    },
    {
      ...empty,
      person: 'P-32',
      outlet: 'Refactor Weekly',
      outlet_url: 'https://refactorweekly.example',
      stage: 'review_published',
      stage_since: '2026-10-15',
      access: trial('2026-10-10', '2026-12-09', 'Refactor Weekly trial'),
      deliverables: [
        {
          kind: 'review',
          title: 'Review post',
          status: 'published',
          url: 'https://refactorweekly.example/p/reports-without-spreadsheets',
          due: null,
          published_on: '2026-10-15',
        },
      ],
      reach: { audience: 9800, as_of: '2026-10-01', source: 'Newsletter subscriber count' },
      value_given: { amount_minor: 48000, currency: 'USD' },
      link_code: 'rw-rev',
      visits: 840,
      feedback: [
        {
          quote: 'Comment order in review threads confused the team',
          source: 'Review post',
          task_key: null,
          at: '2026-10-16T09:00:00Z',
        },
      ],
      events: [
        { kind: 'created', at: '2026-09-30T09:00:00Z', detail: '', from: null, to: 'researching' },
        {
          kind: 'access',
          at: '2026-10-10T10:00:00Z',
          detail: 'Trial, 60 days',
          from: null,
          to: null,
        },
        {
          kind: 'stage',
          at: '2026-10-15T17:00:00Z',
          detail: 'Review is live',
          from: 'access_granted',
          to: 'review_published',
        },
      ],
      created_at: '2026-09-30T09:00:00Z',
    },
    {
      ...empty,
      person: 'P-33',
      outlet: 'The Agentic Dev',
      outlet_url: 'https://agenticdev.example',
      stage: 'access_granted',
      stage_since: '2026-10-12',
      access: trial('2026-10-12', '2026-12-11', 'The Agentic Dev trial'),
      deliverables: [
        {
          kind: 'review',
          title: 'Review post',
          status: 'planned',
          url: null,
          due: '2026-10-28',
          published_on: null,
        },
      ],
      value_given: { amount_minor: 48000, currency: 'USD' },
      events: [
        { kind: 'created', at: '2026-10-01T09:00:00Z', detail: '', from: null, to: 'researching' },
        {
          kind: 'access',
          at: '2026-10-12T10:00:00Z',
          detail: 'Trial, 60 days',
          from: null,
          to: null,
        },
      ],
      created_at: '2026-10-01T09:00:00Z',
    },
    {
      ...empty,
      person: 'P-34',
      outlet: 'Pull Request Club',
      outlet_url: 'https://prclub.example',
      stage: 'replied',
      stage_since: '2026-10-14',
      notes: 'Waiting for her go-ahead before we open a trial workspace.',
      events: [
        { kind: 'created', at: '2026-10-08T09:00:00Z', detail: '', from: null, to: 'researching' },
        {
          kind: 'stage',
          at: '2026-10-14T12:00:00Z',
          detail: 'She replied with questions',
          from: 'contacted',
          to: 'replied',
        },
      ],
      created_at: '2026-10-08T09:00:00Z',
    },
    {
      ...empty,
      person: 'P-35',
      outlet: 'Stack Notes',
      outlet_url: 'https://stacknotes.example',
      stage: 'contacted',
      stage_since: '2026-10-20',
      events: [
        { kind: 'created', at: '2026-10-15T09:00:00Z', detail: '', from: null, to: 'researching' },
        {
          kind: 'stage',
          at: '2026-10-20T09:00:00Z',
          detail: 'Sent the first email',
          from: 'researching',
          to: 'contacted',
        },
      ],
      created_at: '2026-10-15T09:00:00Z',
    },
  ],
};
