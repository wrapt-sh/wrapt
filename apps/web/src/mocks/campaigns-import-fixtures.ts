import type {
  CampaignAdAccount,
  CampaignAdConnector,
  CampaignAdImportRun,
  CampaignAdObject,
  CampaignAdUnattributed,
  CampaignImportSummary,
} from '@wrapt/api-client/platform';

/*
 * The state and fixtures of the ad-spend import mock (CM6d; ADR-0108): ad accounts, ad objects and
 * the import runs, the unattributed spend, the connector list and the per-campaign summaries.
 * They follow the mockup's `CP_ACC`, `CP_OBJ` and `CP_IMP` (`mockup/campaigns.js`): Acme accounts
 * on Meta, Google and LinkedIn, MC-2 with two sources, an overlap and reach rows, MC-6 with one.
 * Fictional data only. Dates are relative to the day the state is built, so a screen always shows
 * "yesterday" as the last import; the first day of a summary is the campaign's own start. The summaries are fixed: mapping an object here does not move
 * spend between summaries (the backend does; the mock has no spend days).
 */

export type MockAdAccount = CampaignAdAccount;
export type MockAdObject = CampaignAdObject;
export type MockAdRun = CampaignAdImportRun;

interface ImportState {
  accounts: MockAdAccount[];
  objects: MockAdObject[];
  runs: MockAdRun[];
  unattributed: CampaignAdUnattributed[];
  connectors: CampaignAdConnector[];
  /** The summary of a campaign by key; a campaign without an entry has an empty one. */
  summaries: Map<string, CampaignImportSummary>;
  nextRun: number;
}

export const importMock: ImportState = {
  accounts: [],
  objects: [],
  runs: [],
  unattributed: [],
  connectors: [],
  summaries: new Map(),
  nextRun: 1,
};

const PROJECT_ID = '0198c0f0-0000-7000-8000-000000000001';
const accountId = (n: number): string =>
  `0198c0a0-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;
const objectId = (n: number): string =>
  `0198c0b0-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;
export const runId = (n: number): string =>
  `0198c0c0-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;

const dayMs = 86_400_000;
const todayDay = (): string => new Date().toISOString().slice(0, 10);
/** `YYYY-MM-DD`, `days` after (before, when negative) today. */
export const dayFromToday = (days: number): string =>
  new Date(Date.parse(`${todayDay()}T00:00:00Z`) + days * dayMs).toISOString().slice(0, 10);
const stamp = (days: number, time = '03:00:00'): string => `${dayFromToday(days)}T${time}Z`;
const usd = (amount: number) => ({ amount_minor: amount * 100, currency: 'USD' });

function buildAccounts(): MockAdAccount[] {
  const base = {
    project_id: PROJECT_ID,
    timezone: 'UTC',
    backfill_from: null,
    status_detail: '',
  };
  return [
    {
      ...base,
      id: accountId(1),
      platform: 'meta',
      platform_account_id: '1204411',
      name: 'Acme Growth EU',
      currency: 'USD',
      status: 'active',
      last_success_at: stamp(-1),
      token_expires_at: stamp(9, '00:00:00'),
    },
    {
      ...base,
      id: accountId(2),
      platform: 'meta',
      platform_account_id: '1204978',
      name: 'Acme Dev Tools',
      currency: 'USD',
      status: 'off',
      last_success_at: null,
      token_expires_at: stamp(9, '00:00:00'),
    },
    {
      ...base,
      id: accountId(3),
      platform: 'google',
      platform_account_id: '318-204-7788',
      name: 'Acme Search',
      currency: 'USD',
      status: 'active',
      last_success_at: stamp(-1),
      token_expires_at: null,
    },
    {
      ...base,
      id: accountId(4),
      platform: 'google',
      platform_account_id: '318-204-9001',
      name: 'Acme Brand EU',
      currency: 'EUR',
      status: 'blocked_currency',
      status_detail:
        'This account is billed in EUR and the company currency is USD. Nothing is imported; amounts are never converted.',
      last_success_at: null,
      token_expires_at: null,
    },
    {
      ...base,
      id: accountId(5),
      platform: 'linkedin',
      platform_account_id: '512004981',
      name: 'Acme B2B Ads',
      currency: 'USD',
      status: 'needs_reauth',
      status_detail:
        'The token expired. Put a new token in Admin, Integrations, then resync. Imported days stay and are marked stale.',
      last_success_at: stamp(-9),
      token_expires_at: stamp(-2, '00:00:00'),
    },
  ];
}

type ObjectSeed = {
  n: number;
  account: number;
  kind: 'campaign' | 'adset';
  name: string;
  spend: number;
  first: number;
  last: number;
  state: 'unmapped' | 'ambiguous' | 'mapped' | 'ignored';
  platform: 'meta' | 'google' | 'linkedin';
  parent?: { n: number; name: string };
  utm?: string[];
  suggestion?: { campaign: string; reason: string };
  campaign?: string;
  how?: 'manual' | 'utm' | 'naming';
  why?: string;
};

// First and last day seen are days before today (the mockup's 2026-10-19 is "yesterday").
const OBJECT_SEEDS: ObjectSeed[] = [
  {
    n: 1,
    account: 1,
    platform: 'meta',
    kind: 'campaign',
    name: 'Spring launch | prospecting',
    spend: 640,
    first: -51,
    last: -1,
    state: 'unmapped',
  },
  {
    n: 2,
    account: 1,
    platform: 'meta',
    kind: 'adset',
    name: 'Retargeting | webinar attendees',
    parent: { n: 1, name: 'Spring launch | prospecting' },
    spend: 210,
    first: -38,
    last: -1,
    state: 'unmapped',
  },
  {
    n: 3,
    account: 1,
    platform: 'meta',
    kind: 'campaign',
    name: 'Agents night teaser',
    spend: 180,
    first: -42,
    last: -1,
    state: 'unmapped',
    utm: ['mc-4'],
    suggestion: { campaign: 'MC-4', reason: 'utm_campaign “mc-4” is the key MC-4 in another case' },
  },
  {
    n: 4,
    account: 3,
    platform: 'google',
    kind: 'campaign',
    name: 'Brand | search',
    spend: 1150,
    first: -65,
    last: -1,
    state: 'unmapped',
  },
  {
    n: 5,
    account: 3,
    platform: 'google',
    kind: 'campaign',
    name: 'Report generation | search',
    spend: 760,
    first: -65,
    last: -1,
    state: 'unmapped',
  },
  {
    n: 6,
    account: 3,
    platform: 'google',
    kind: 'campaign',
    name: 'Competitors | search',
    spend: 420,
    first: -49,
    last: -1,
    state: 'ambiguous',
    utm: ['linkedin-pilot-ads', 'webinar-reports'],
  },
  {
    n: 7,
    account: 5,
    platform: 'linkedin',
    kind: 'campaign',
    name: 'Dev leads | sponsored content',
    spend: 980,
    first: -49,
    last: -9,
    state: 'unmapped',
  },
  {
    n: 8,
    account: 3,
    platform: 'google',
    kind: 'campaign',
    name: 'Test campaign (do not use)',
    spend: 0,
    first: -78,
    last: -76,
    state: 'ignored',
    why: 'Internal test, no real spend',
  },
  {
    n: 9,
    account: 1,
    platform: 'meta',
    kind: 'campaign',
    name: 'LinkedIn pilot retargeting',
    spend: 800,
    first: -44,
    last: -1,
    state: 'mapped',
    campaign: 'MC-2',
    how: 'manual',
  },
  {
    n: 10,
    account: 5,
    platform: 'linkedin',
    kind: 'campaign',
    name: 'Pilot program | founders',
    spend: 1980,
    first: -44,
    last: -9,
    state: 'mapped',
    campaign: 'MC-2',
    how: 'utm',
    utm: ['linkedin-pilot-ads'],
  },
  {
    n: 11,
    account: 3,
    platform: 'google',
    kind: 'campaign',
    name: 'MC-6 launch | search',
    spend: 1240,
    first: -65,
    last: -7,
    state: 'mapped',
    campaign: 'MC-6',
    how: 'naming',
  },
];

function buildObjects(): MockAdObject[] {
  return OBJECT_SEEDS.map((s) => ({
    id: objectId(s.n),
    account_id: accountId(s.account),
    platform: s.platform,
    platform_object_id: String(9_000_000 + s.n),
    kind: s.kind,
    name: s.name,
    state: s.state,
    campaign: s.campaign ?? null,
    how: s.how ?? null,
    ignore_reason: s.why ?? null,
    parent_id: s.parent === undefined ? null : objectId(s.parent.n),
    parent_name: s.parent?.name ?? null,
    spend_30d: s.spend === 0 ? null : usd(s.spend),
    first_seen_at: stamp(s.first, '00:00:00'),
    last_seen_at: stamp(s.last, '00:00:00'),
    utm_values: s.utm ?? [],
    suggestion: s.suggestion ?? null,
  }));
}

function buildRuns(): MockAdRun[] {
  const run = (n: number, account: number, kind: string, status: string): MockAdRun => ({
    id: runId(n),
    account_id: accountId(account),
    kind,
    status,
    window_from: dayFromToday(-90),
    window_to: dayFromToday(-1),
    requested_at: stamp(-1, '02:00:00'),
    started_at: stamp(-1, '02:00:05'),
    finished_at: stamp(-1, '02:01:10'),
    days_read: 90,
    days_changed: 1,
    entries_written: 2,
    error_code: null,
  });
  return [
    run(1, 1, 'daily', 'completed'),
    run(2, 3, 'daily', 'completed'),
    {
      ...run(3, 5, 'daily', 'failed'),
      error_code: 'token_expired',
      days_read: 0,
      days_changed: 0,
      entries_written: 0,
    },
  ];
}

function buildUnattributed(): CampaignAdUnattributed[] {
  const month = dayFromToday(-1).slice(0, 7);
  return [
    { platform: 'google', month, amount: usd(2330), objects: 3 },
    { platform: 'meta', month, amount: usd(1030), objects: 3 },
    { platform: 'linkedin', month, amount: usd(980), objects: 1 },
  ];
}

function buildConnectors(): CampaignAdConnector[] {
  return [
    { provider: 'meta_ads', name: 'Meta Ads', platform: 'meta', installed: true, connected: true },
    {
      provider: 'google_ads',
      name: 'Google Ads',
      platform: 'google',
      installed: true,
      connected: true,
    },
    {
      provider: 'linkedin_ads',
      name: 'LinkedIn Ads',
      platform: 'linkedin',
      installed: true,
      connected: true,
    },
    // Installed, nobody connected it yet: a "Connect in Admin, Integrations" card.
    {
      provider: 'tiktok_ads',
      name: 'TikTok Ads',
      platform: 'tiktok',
      installed: true,
      connected: false,
    },
    // Not installed and no accounts: no card.
    {
      provider: 'reddit_ads',
      name: 'Reddit Ads',
      platform: 'reddit',
      installed: false,
      connected: false,
    },
  ];
}

function buildSummaries(): Map<string, CampaignImportSummary> {
  const summaries = new Map<string, CampaignImportSummary>();
  summaries.set('MC-2', {
    sources: [
      {
        platform: 'linkedin',
        spend: usd(1980),
        impressions: 412_300,
        clicks: 3120,
        first_day: '2026-10-06',
        imported_through: dayFromToday(-9),
        stale_since: dayFromToday(-9),
        objects: 1,
        status: 'needs_reauth',
        pending_restatements: 0,
      },
      {
        platform: 'meta',
        spend: usd(800),
        impressions: 188_000,
        clicks: 1460,
        first_day: '2026-10-06',
        imported_through: dayFromToday(-1),
        stale_since: null,
        objects: 1,
        status: 'active',
        pending_restatements: 0,
      },
    ],
    reach: [
      {
        platform: 'linkedin',
        object: 'Pilot program | founders',
        kind: 'campaign',
        window_from: '2026-10-06',
        window_to: dayFromToday(-9),
        reach: 96_400,
        approximate: false,
        available: true,
        reason: null,
      },
      {
        platform: 'meta',
        object: 'Pilot attendees retargeting',
        kind: 'adset',
        window_from: '2026-10-06',
        window_to: dayFromToday(-1),
        reach: 44_100,
        approximate: true,
        available: true,
        reason: null,
      },
      {
        platform: 'meta',
        object: 'LinkedIn pilot retargeting',
        kind: 'campaign',
        window_from: '2026-10-06',
        window_to: dayFromToday(-1),
        reach: 0,
        approximate: false,
        available: false,
        reason: 'ad_set_override',
      },
    ],
    // The overlaps are worked out from the hand entries in `campaigns-import.ts`.
    overlaps: [],
  });
  summaries.set('MC-6', {
    sources: [
      {
        platform: 'google',
        spend: usd(1240),
        impressions: 96_000,
        clicks: 5800,
        first_day: '2026-09-15',
        imported_through: dayFromToday(-1),
        stale_since: null,
        objects: 1,
        status: 'active',
        pending_restatements: 0,
      },
    ],
    reach: [],
    overlaps: [],
  });
  return summaries;
}

/** Back to the fixtures (called by `resetMockCampaigns`). */
export function resetCampaignsImport(): void {
  importMock.accounts = buildAccounts();
  importMock.objects = buildObjects();
  importMock.runs = buildRuns();
  importMock.unattributed = buildUnattributed();
  importMock.connectors = buildConnectors();
  importMock.summaries = buildSummaries();
  importMock.nextRun = 100;
}

resetCampaignsImport();
