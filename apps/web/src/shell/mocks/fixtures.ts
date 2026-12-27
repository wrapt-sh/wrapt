/**
 * Fictional data for the shell's mock resolver and search provider, derived from the mockup
 * (mockup/data.js). Every person, company and number is invented; domains use `.example`.
 * Loaded through a dynamic import() so it stays out of the initial chunk (budgets: mustBeLazy).
 */
import type { ResolveState } from '../refs/types';

export interface FixtureEntity {
  ref: string;
  /** Module id of the owner (`tasks`, `crm`, ...). */
  module: string;
  /** Singular entity type (`task`, `company`, ...); also the search group kind. */
  kind: string;
  title: string;
  subtitle?: string;
  snippet?: string;
  /** Facet shown on the chip (task status, experiment state). */
  status: string | null;
  /** Where the entity lives in the app. */
  url: string;
  /** `active` unless stated. */
  state?: ResolveState;
  can_restore?: boolean;
  /** Data class a member needs to read it; without it the entity is `restricted`. */
  dataClass?: string;
}

const task = (n: number, title: string, status: string, subtitle: string): FixtureEntity => ({
  ref: `T-${n.toString()}`,
  module: 'tasks',
  kind: 'task',
  title,
  subtitle,
  status,
  url: `/tasks/T-${n.toString()}`,
});

export const TASKS: FixtureEntity[] = [
  task(
    226,
    'Prep Kestrel intro: research their stack and agent usage',
    'todo',
    'Tom Becker · Sales',
  ),
  task(224, 'Extend AB-14 to 21 days', 'todo', 'Sofia Reyes · A/B test'),
  task(221, 'Trial-length test proposal: 14 vs 30 days', 'backlog', 'Sofia Reyes · A/B test'),
  task(218, 'Pricing page: annual billing as the default', 'doing', 'Sofia Reyes · A/B test'),
  task(216, 'Check that acme skills behave the same under Codex', 'todo', 'Daniel Park · Wrapt'),
  task(215, 'Send SOC 2 summary and DPA to Halcyon Pay', 'doing', 'Tom Becker · Sales'),
  task(214, 'Detect repo language before report generation', 'doing', 'Maya Ortiz · Development'),
  task(212, 'Rotate shared account automatically on rate limit', 'review', 'Daniel Park · Wrapt'),
  task(
    211,
    'Recorder bot joins Google Meet from the calendar invite',
    'doing',
    'Daniel Park · Wrapt',
  ),
  task(209, 'Move thread VMs to base image wrapt-2026.10', 'review', 'Maya Ortiz · Infrastructure'),
  task(
    207,
    '🚀 Rocket launch checklist for the webinar landing page',
    'todo',
    'Sofia Reyes · Marketing',
  ),
  {
    ...task(
      205,
      'Quality Check: list failing tests in the PR comment',
      'doing',
      'Maya Ortiz · Development',
    ),
    snippet: 'Northwind asked for this: the PR comment should list which tests are failing.',
  },
  {
    ...task(12, 'Old onboarding checklist', 'done', 'Deleted'),
    state: 'deleted',
    can_restore: true,
  },
];

export const MEETINGS: FixtureEntity[] = [
  {
    ref: 'M-44',
    module: 'meetings',
    kind: 'meeting',
    title: 'All-hands',
    subtitle: 'Oct 23 · Meet',
    status: 'scheduled',
    url: '/meetings/M-44',
  },
  {
    ref: 'M-43',
    module: 'meetings',
    kind: 'meeting',
    title: 'Kestrel Robotics: intro call',
    subtitle: 'Oct 21 · Meet',
    status: 'scheduled',
    url: '/meetings/M-43',
  },
  {
    ref: 'M-41',
    module: 'meetings',
    kind: 'meeting',
    title: 'Growth sync',
    subtitle: 'Oct 20 · Meet',
    snippet: 'Then we do not call it early. Let us extend the pricing test to twenty-one days.',
    status: 'done',
    url: '/meetings/M-41',
  },
  {
    ref: 'M-40',
    module: 'meetings',
    kind: 'meeting',
    title: 'Northwind: pilot week 3 check-in',
    subtitle: 'Oct 16 · Zoom',
    snippet: 'Reviewers want the list, with links to the tests that failed.',
    status: 'done',
    url: '/meetings/M-40',
  },
];

export const THREADS: FixtureEntity[] = [
  {
    ref: 'TH-1',
    module: 'threads',
    kind: 'thread',
    title: 'Quality Check: failing tests in PR comment',
    subtitle: 'Claude Code · running',
    status: 'running',
    url: '/threads/TH-1',
  },
  {
    ref: 'TH-2',
    module: 'threads',
    kind: 'thread',
    title: 'Annual billing default: pricing page variant',
    subtitle: 'Codex · done',
    status: 'done',
    url: '/threads/TH-2',
  },
];

export const LOOPS: FixtureEntity[] = [
  {
    ref: 'L-1',
    module: 'loops',
    kind: 'loop',
    title: 'Enrich new CRM companies',
    subtitle: 'Claude Code · active',
    status: 'active',
    url: '/loops/L-1',
  },
  {
    ref: 'L-3',
    module: 'loops',
    kind: 'loop',
    title: 'Weekly product digest',
    subtitle: 'Claude Code · active',
    status: 'active',
    url: '/loops/L-3',
  },
];

export const NOTES: FixtureEntity[] = [
  {
    ref: 'N-1',
    module: 'notes',
    kind: 'note',
    title: 'Acme positioning v3',
    subtitle: 'Product',
    snippet: 'Acme keeps reports up to date. A team describes a report once.',
    status: null,
    url: '/notes/N-1',
  },
  {
    ref: 'N-2',
    module: 'notes',
    kind: 'note',
    title: 'Pricing page: annual-first hypothesis',
    subtitle: 'Growth',
    status: null,
    url: '/notes/N-2',
  },
];

export const EXPERIMENTS: FixtureEntity[] = [
  {
    ref: 'AB-14',
    module: 'ab',
    kind: 'experiment',
    title: 'Pricing page: annual billing as the default',
    subtitle: 'Running · Web /pricing',
    status: 'running',
    url: '/ab/AB-14',
  },
  {
    ref: 'AB-15',
    module: 'ab',
    kind: 'experiment',
    title: 'Trial length: 14 vs 30 days',
    subtitle: 'Draft · App signup',
    status: 'draft',
    url: '/ab/AB-15',
  },
];

export const COMPANIES: FixtureEntity[] = [
  {
    ref: 'C-41',
    module: 'crm',
    kind: 'company',
    title: 'Kestrel Robotics',
    subtitle: 'kestrel-robotics.example',
    status: 'inbound',
    url: '/crm/companies/C-41',
    dataClass: 'dc:crm.pii',
  },
  {
    ref: 'C-7',
    module: 'crm',
    kind: 'company',
    title: 'Halcyon Pay',
    subtitle: 'halcyon.example',
    status: 'pilot',
    url: '/crm/companies/C-7',
    dataClass: 'dc:crm.pii',
  },
  {
    ref: 'C-43',
    module: 'crm',
    kind: 'company',
    title: 'Tessellate AI',
    subtitle: 'tessellate.example',
    status: 'inbound',
    url: '/crm/companies/C-43',
    dataClass: 'dc:crm.pii',
  },
];

export const PEOPLE: FixtureEntity[] = [
  {
    ref: 'P-3',
    module: 'crm',
    kind: 'person',
    title: 'Jonas Weber',
    subtitle: 'Head of Engineering · Kestrel Robotics',
    status: null,
    url: '/crm/people/P-3',
    dataClass: 'dc:crm.pii',
  },
];

const campaign = (
  n: number,
  title: string,
  type: string,
  status: string,
  statusLabel: string,
): FixtureEntity => ({
  ref: `MC-${n.toString()}`,
  module: 'campaigns',
  kind: 'campaign',
  title,
  subtitle: `${type} · ${statusLabel}`,
  status,
  url: `/campaigns/MC-${n.toString()}`,
});

/** The mockup's campaigns (`mockup/campaigns.js`), by key, type and status. */
export const CAMPAIGNS: FixtureEntity[] = [
  campaign(1, 'Thought leadership: dev-tool bloggers', 'Thought leadership', 'live', 'Live'),
  campaign(2, 'LinkedIn ads: pilot program', 'Paid ads', 'live', 'Live'),
  campaign(3, 'Webinar: Reports without spreadsheets', 'Webinar', 'live', 'Live'),
  campaign(4, 'Berlin meetup: reporting night', 'Event', 'planned', 'Planned'),
  campaign(5, 'Cold outreach: engineering managers', 'Outreach', 'paused', 'Paused'),
  campaign(6, 'Launch: report generation', 'Launch', 'measuring', 'Measuring'),
  campaign(7, 'Reddit ads test', 'Paid ads', 'stopped', 'Stopped'),
  campaign(8, 'Blog series: why reports go stale', 'Content', 'closed', 'Closed'),
];

export const ENTITIES: readonly FixtureEntity[] = [
  ...TASKS,
  ...MEETINGS,
  ...THREADS,
  ...LOOPS,
  ...NOTES,
  ...EXPERIMENTS,
  ...COMPANIES,
  ...PEOPLE,
  ...CAMPAIGNS,
];

/** The people of the mock workspace (the fictional team). */
export const TEAM = [
  { id: 'maya', name: 'Maya Lind', handle: '@maya', role: 'Product' },
  { id: 'mo', name: 'Maya Ortiz', handle: '@mortiz', role: 'Engineering' },
  { id: 'dp', name: 'Daniel Park', handle: '@dpark', role: 'Engineering' },
  { id: 'sr', name: 'Sofia Reyes', handle: '@sreyes', role: 'Growth' },
  { id: 'tb', name: 'Tom Becker', handle: '@tbecker', role: 'Pilots and sales' },
  { id: 'pr', name: 'Priya Rao', handle: '@prao', role: 'Design' },
] as const;

/**
 * Resolver cases that are not plain entities: aliases, merges, external refs, and the guard
 * cases of plan 4.4 (a merge cycle and four unsafe urls).
 */
export const ALIASES: Readonly<Record<string, string>> = { 'OLD-41': 'M-41' };
export const MERGED: Readonly<Record<string, string>> = {
  'C-912': 'C-7',
  'C-90': 'C-91',
  'C-91': 'C-90',
};
export const EXTERNAL: Readonly<Record<string, { title: string; url: string }>> = {
  'stripe:acme:cus_123': {
    title: 'Customer cus_123 (Stripe, Quince)',
    url: '/revenue/customers/cus_123',
  },
};
/** Active tasks whose resolver `url` carries a fragment the shell may follow. */
export const FRAGMENT_URLS: Readonly<Record<string, string>> = {
  'T-305': '/tasks/T-305#comments',
};
/** Active tasks whose `url` the shell must not follow. */
export const UNSAFE_URLS: Readonly<Record<string, string>> = {
  'T-300': 'https://evil.example/x',
  'T-301': '//evil.example/x',
  'T-302': 'javascript:alert(1)',
  'T-303': '/r/T-303',
  // TanStack Router matches /r/$ case-insensitively, so the guard must too.
  'T-304': '/R/T-304',
};
