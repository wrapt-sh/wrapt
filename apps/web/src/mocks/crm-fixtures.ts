/**
 * The CRM fixtures of the mocks (CC4b P1), built from the mockup's `COMPANIES`, `STAGES`,
 * `PRICE_PER_SEAT` and owners (`mockup/data.js`). The order is the mockup's: Kestrel Robotics is
 * `C-1` with deal `D-1`, and the contacts take `P-1…` in company order. Fictional data only, with
 * `.example` domains.
 */
import { MOCK_USERS } from './fixtures';

/** The mockup's price per seat, in cents. */
export const PRICE_PER_SEAT_CENTS = 8000;

export const PIPELINE_SLUG = 'sales';

/** The mockup's `STAGES` with the kind the API gives each. */
export const STAGES: readonly {
  key: string;
  name: string;
  kind: 'open' | 'won' | 'lost';
}[] = [
  { key: 'inbound', name: 'Inbound', kind: 'open' },
  { key: 'contacted', name: 'Contacted', kind: 'open' },
  { key: 'demo', name: 'Demo', kind: 'open' },
  { key: 'pilot', name: 'Pilot', kind: 'open' },
  { key: 'won', name: 'Won', kind: 'won' },
  { key: 'lost', name: 'Lost', kind: 'lost' },
];

export const LOST_REASONS: readonly string[] = [
  'Building in-house',
  'Chose a competitor',
  'No budget this year',
  'No response',
  'Not a fit',
];

/** The mockup's owners (`PEOPLE`) as the mock users that stand in for them. */
const OWNER_USER = {
  nf: MOCK_USERS[0]?.user.id ?? '',
  tb: MOCK_USERS[1]?.user.id ?? '',
  sr: MOCK_USERS[5]?.user.id ?? '',
} as const;
export type MockupOwner = keyof typeof OWNER_USER;
export const ownerId = (owner: MockupOwner | null): string | null =>
  owner === null ? null : OWNER_USER[owner];

export interface FixtureContact {
  name: string;
  title: string;
  email: string;
}

export interface FixtureCompany {
  name: string;
  site: string;
  stage: string;
  owner: MockupOwner | null;
  orgSize: number;
  seats: number;
  useCases: string[];
  industry: string[];
  regions: string[];
  languages: string[];
  source: string;
  existing: boolean;
  pilotStart?: string;
  lostReason?: string;
  next: ['Follow-up' | 'Meeting', string] | null;
  since: string;
  contacts: FixtureContact[];
  /** Meeting and task counts the board card shows. */
  meetings: number;
  tasks: number;
}

export const FIXTURE_COMPANIES: readonly FixtureCompany[] = [
  {
    name: 'Kestrel Robotics',
    site: 'kestrel-robotics.example',
    stage: 'inbound',
    owner: 'tb',
    orgSize: 220,
    seats: 60,
    useCases: ['Sales'],
    industry: ['Software'],
    regions: ['Europe'],
    languages: ['English'],
    source: 'Signup from /pricing',
    existing: false,
    next: ['Meeting', '2026-10-21'],
    since: '2026-10-17',
    contacts: [
      {
        name: 'Jonas Weber',
        title: 'Head of Engineering',
        email: 'jonas@kestrel-robotics.example',
      },
    ],
    meetings: 1,
    tasks: 1,
  },
  {
    name: 'Tessellate AI',
    site: 'tessellate.example',
    stage: 'inbound',
    owner: null,
    orgSize: 45,
    seats: 30,
    useCases: ['Operations', 'Support'],
    industry: ['Software'],
    regions: ['North America'],
    languages: ['English'],
    source: 'Product signup',
    existing: false,
    next: null,
    since: '2026-10-18',
    contacts: [{ name: 'Lea Moreau', title: 'CTO', email: 'lea@tessellate.example' }],
    meetings: 0,
    tasks: 0,
  },
  {
    name: 'Driftwood CMS',
    site: 'driftwood.example',
    stage: 'inbound',
    owner: 'sr',
    orgSize: 120,
    seats: 25,
    useCases: ['Marketing'],
    industry: ['Software'],
    regions: ['Europe'],
    languages: ['German'],
    source: 'Webinar registration',
    existing: true,
    next: ['Follow-up', '2026-10-22'],
    since: '2026-10-19',
    contacts: [
      { name: 'Sam Okafor', title: 'Engineering Manager', email: 'sam@driftwood.example' },
    ],
    meetings: 0,
    tasks: 0,
  },
  {
    name: 'Brightline Health',
    site: 'brightline.example',
    stage: 'contacted',
    owner: 'tb',
    orgSize: 2400,
    seats: 400,
    useCases: ['Marketing'],
    industry: ['Healthcare'],
    regions: ['North America'],
    languages: ['English'],
    source: 'Outbound',
    existing: false,
    next: ['Follow-up', '2026-10-19'],
    since: '2026-10-02',
    contacts: [
      { name: 'Grace Lin', title: 'Director of Platform', email: 'grace.lin@brightline.example' },
      { name: 'Omar Haddad', title: 'Security Architect', email: 'omar@brightline.example' },
    ],
    meetings: 0,
    tasks: 0,
  },
  {
    name: 'Mosaic Retail',
    site: 'mosaic.example',
    stage: 'contacted',
    owner: 'sr',
    orgSize: 900,
    seats: 70,
    useCases: ['Sales', 'Support'],
    industry: ['Retail'],
    regions: ['Europe'],
    languages: ['French'],
    source: 'LinkedIn campaign',
    existing: false,
    next: ['Follow-up', '2026-10-24'],
    since: '2026-10-09',
    contacts: [{ name: 'Ines Duarte', title: 'VP Engineering', email: 'ines@mosaic.example' }],
    meetings: 0,
    tasks: 0,
  },
  {
    name: 'Halcyon Pay',
    site: 'halcyonpay.example',
    stage: 'demo',
    owner: 'tb',
    orgSize: 300,
    seats: 85,
    useCases: ['Operations'],
    industry: ['Finance'],
    regions: ['North America'],
    languages: ['English'],
    source: 'Referral (Fernhill)',
    existing: false,
    next: ['Follow-up', '2026-10-21'],
    since: '2026-10-12',
    contacts: [
      { name: 'Rahul Mehta', title: 'CTO', email: 'rahul@halcyonpay.example' },
      { name: 'Jo Lindqvist', title: 'Engineering Manager', email: 'jo@halcyonpay.example' },
    ],
    meetings: 1,
    tasks: 2,
  },
  {
    name: 'Larkspur Bank',
    site: 'larkspur.example',
    stage: 'demo',
    owner: 'nf',
    orgSize: 5200,
    seats: 600,
    useCases: ['Sales'],
    industry: ['Finance'],
    regions: ['Asia-Pacific'],
    languages: ['English'],
    source: 'Conference',
    existing: true,
    next: ['Meeting', '2026-10-20'],
    since: '2026-10-05',
    contacts: [
      { name: 'Hana Kimura', title: 'CISO', email: 'hana.kimura@larkspur.example' },
      {
        name: 'Victor Hale',
        title: 'Head of Developer Experience',
        email: 'victor.hale@larkspur.example',
      },
    ],
    meetings: 1,
    tasks: 0,
  },
  {
    name: 'Northwind Logistics',
    site: 'northwind-logistics.example',
    stage: 'pilot',
    owner: 'tb',
    orgSize: 1800,
    seats: 240,
    useCases: ['Sales', 'Marketing'],
    industry: ['Logistics'],
    regions: ['Europe'],
    languages: ['English'],
    source: 'Webinar (August)',
    existing: true,
    pilotStart: '2026-09-28',
    next: ['Meeting', '2026-10-23'],
    since: '2026-09-28',
    contacts: [
      {
        name: 'Elena Varga',
        title: 'VP Engineering',
        email: 'elena.varga@northwind-logistics.example',
      },
      {
        name: 'Marcus Dale',
        title: 'Staff Engineer',
        email: 'marcus.dale@northwind-logistics.example',
      },
      { name: 'Ines Kowal', title: 'QA Lead', email: 'ines.kowal@northwind-logistics.example' },
    ],
    meetings: 1,
    tasks: 2,
  },
  {
    name: 'Quillstack',
    site: 'quillstack.example',
    stage: 'pilot',
    owner: 'nf',
    orgSize: 400,
    seats: 120,
    useCases: ['Sales', 'Operations'],
    industry: ['Software'],
    regions: ['North America'],
    languages: ['English'],
    source: 'Hacker News',
    existing: false,
    pilotStart: '2026-10-08',
    next: ['Follow-up', '2026-10-22'],
    since: '2026-10-08',
    contacts: [{ name: 'Ana Petrov', title: 'Head of Platform', email: 'ana@quillstack.example' }],
    meetings: 1,
    tasks: 0,
  },
  {
    name: 'Fernhill Studio',
    site: 'fernhill.example',
    stage: 'won',
    owner: 'nf',
    orgSize: 60,
    seats: 30,
    useCases: ['Sales'],
    industry: ['Software'],
    regions: ['North America'],
    languages: ['English'],
    source: 'Hacker News',
    existing: false,
    next: null,
    since: '2026-10-01',
    contacts: [{ name: 'Mila Novak', title: 'Founder', email: 'mila@fernhill.example' }],
    meetings: 0,
    tasks: 0,
  },
  {
    name: 'Pinecrest Games',
    site: 'pinecrest.example',
    stage: 'won',
    owner: 'tb',
    orgSize: 700,
    seats: 150,
    useCases: ['Sales', 'Operations'],
    industry: ['Software'],
    regions: ['Asia-Pacific'],
    languages: ['Japanese'],
    source: 'Existing customer',
    existing: true,
    next: null,
    since: '2026-09-22',
    contacts: [{ name: 'Erik Sato', title: 'CTO', email: 'erik@pinecrest.example' }],
    meetings: 0,
    tasks: 0,
  },
  {
    name: 'Orbital Freight',
    site: 'orbital.example',
    stage: 'lost',
    owner: 'tb',
    orgSize: 1100,
    seats: 140,
    useCases: ['Marketing'],
    industry: ['Logistics'],
    regions: ['Europe'],
    languages: ['English'],
    source: 'Outbound',
    existing: false,
    lostReason: 'Building in-house',
    next: null,
    since: '2026-09-30',
    contacts: [{ name: 'Petra Lind', title: 'VP Engineering', email: 'petra@orbital.example' }],
    meetings: 0,
    tasks: 0,
  },
];

/** `0192f3c0-<kind>-7000-8000-<n>`: a stable id per fixture row. */
export const fixtureId = (kind: 'c' | 'd' | 'p' | 's' | 'l', n: number): string =>
  `0192f3c0-0000-7000-8${{ c: '0', d: '1', p: '2', s: '3', l: '4' }[kind]}00-${String(n).padStart(12, '0')}`;

export const PIPELINE_ID = '0192f3c0-0000-7000-8500-000000000001';

// ------------------------------------------------------------------------------------------------
// Signals, revenue and product accounts (CC5b P1)
// ------------------------------------------------------------------------------------------------

export interface FixtureSignal {
  /** The company's number in `FIXTURE_COMPANIES` order (`C-n`). */
  company: number;
  /** The mockup's `exp` is the API's `ab`. */
  source: 'web' | 'product' | 'revenue' | 'ab';
  rule:
    | 'web_buying_signal'
    | 'product_account_created'
    | 'product_health_dropped'
    | 'pilot_activity_drop'
    | 'revenue_movement'
    | 'ab_exposure'
    | 'ab_decision';
  severity: 'info' | 'notify';
  text: string;
  at: string;
  /** Not yet acknowledged (the mockup's third tuple member). */
  isNew: boolean;
  evidence?: { module: 'web' | 'product' | 'revenue' | 'ab'; target: string; label: string };
}

/**
 * The mockup's `signals` of Kestrel Robotics (C-1), Tessellate AI (C-2), Driftwood CMS (C-3) and
 * Northwind Logistics (C-8), same texts and the same "new" flags, plus one revenue movement for
 * Pinecrest Games (C-11), which has no open deal. Three are new. Revenue signals are for holders
 * of the revenue data class only.
 */
export const FIXTURE_SIGNALS: readonly FixtureSignal[] = [
  {
    company: 1,
    source: 'web',
    rule: 'web_buying_signal',
    severity: 'notify',
    text: 'Pricing page 3× and docs quickstart this week, 3 people',
    at: '2026-10-27T08:00:00.000Z',
    isNew: true,
    evidence: {
      module: 'web',
      target: '/web/companies/C-1?date=2026-10-27',
      label: 'Visits of Kestrel Robotics',
    },
  },
  {
    company: 1,
    source: 'product',
    rule: 'product_account_created',
    severity: 'info',
    text: 'Trial workspace created Oct 17; reports generated for 1 repo',
    at: '2026-10-17T12:00:00.000Z',
    isNew: false,
  },
  {
    company: 1,
    source: 'ab',
    rule: 'ab_exposure',
    severity: 'info',
    text: 'Saw AB-14 variant B (annual default)',
    at: '2026-10-18T09:30:00.000Z',
    isNew: false,
    evidence: { module: 'ab', target: 'AB-14', label: 'AB-14' },
  },
  {
    company: 2,
    source: 'product',
    rule: 'product_account_created',
    severity: 'notify',
    text: 'Workspace active 3 of the last 4 days; 9 imports',
    at: '2026-10-26T16:00:00.000Z',
    isNew: true,
  },
  {
    company: 3,
    source: 'web',
    rule: 'web_buying_signal',
    severity: 'info',
    text: 'Registered for the Nov 5 webinar',
    at: '2026-10-19T10:00:00.000Z',
    isNew: false,
  },
  {
    company: 8,
    source: 'product',
    rule: 'product_account_created',
    severity: 'notify',
    text: 'Workspace northwind: 31 weekly active users, 212 imports in 7 days',
    at: '2026-10-27T07:00:00.000Z',
    isNew: true,
  },
  {
    company: 8,
    source: 'web',
    rule: 'web_buying_signal',
    severity: 'info',
    text: '14 docs and changelog visits from 5 people this week',
    at: '2026-10-25T11:00:00.000Z',
    isNew: false,
  },
  {
    company: 8,
    source: 'ab',
    rule: 'ab_exposure',
    severity: 'info',
    text: 'In AB-13 variant B (new teammates onboarding)',
    at: '2026-10-20T09:00:00.000Z',
    isNew: false,
    evidence: { module: 'ab', target: 'AB-13', label: 'AB-13' },
  },
  {
    company: 11,
    source: 'revenue',
    rule: 'revenue_movement',
    severity: 'info',
    text: 'Expansion +$1,500 MRR (120 → 150 seats)',
    at: '2026-10-22T09:00:00.000Z',
    isNew: false,
  },
];

export interface FixtureRevenue {
  company: number;
  customer: string;
  plan: string;
  /** The API's billing interval: `month` or `year` (the mockup's quarterly is not one). */
  interval: 'month' | 'year';
  seats: number;
  /** Dollars. */
  mrr: number;
  since: string;
}

/** The mockup's `REV.top` rows that are CRM companies (`crm` set). */
export const FIXTURE_REVENUE: readonly FixtureRevenue[] = [
  {
    company: 11,
    customer: 'cus_pinecrest',
    plan: 'Team',
    interval: 'year',
    seats: 150,
    mrr: 7500,
    since: '2026-09-22',
  },
  {
    company: 9,
    customer: 'cus_quillstack',
    plan: 'Pilot',
    interval: 'month',
    seats: 30,
    mrr: 1800,
    since: '2026-10-08',
  },
  {
    company: 10,
    customer: 'cus_fernhill',
    plan: 'Team',
    interval: 'month',
    seats: 30,
    mrr: 1800,
    since: '2026-10-01',
  },
  {
    company: 8,
    customer: 'cus_northwind',
    plan: 'Pilot',
    interval: 'month',
    seats: 24,
    mrr: 1440,
    since: '2026-09-28',
  },
];

/** The mockup's `REV.movements` of the paying companies, as the revenue panel's lines. */
export const FIXTURE_MOVEMENTS: readonly {
  company: number;
  at: string;
  text: string;
}[] = [
  { company: 11, at: '2026-10-22T09:00:00.000Z', text: 'Expansion +$1,500 MRR (120 → 150 seats)' },
];

export interface FixtureAccount {
  company: number;
  ref: string;
  name: string;
  /** Weekly active users. */
  wau: number;
}

/** Product accounts linked to companies (workspace names of the mockup). */
export const FIXTURE_ACCOUNTS: readonly FixtureAccount[] = [
  { company: 8, ref: 'workspace:northwind', name: 'northwind', wau: 31 },
  { company: 11, ref: 'workspace:pinecrest', name: 'pinecrest', wau: 96 },
  { company: 10, ref: 'workspace:fernhill', name: 'fernhill', wau: 28 },
];

/** People seen on the web in the last seven days: the mockup's web signal texts. */
export const FIXTURE_WEB_WEEK: Readonly<Record<number, { people: number; views: number }>> = {
  1: { people: 3, views: 14 },
  8: { people: 5, views: 14 },
};

export const signalId = (n: number): string =>
  `0192f3c0-0000-7000-8800-${String(n).padStart(12, '0')}`;
