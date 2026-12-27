import { describe, expect, it } from 'vitest';
import {
  ALL_OFF_TITLE,
  CONNECT_TEXT,
  NO_CONNECTOR_TITLE,
  OBJECT_FILTERS,
  ambiguousText,
  connectorCards,
  filterCounts,
  filterObjects,
  importPageState,
  importedThroughText,
  isImportedEntry,
  manualSpend,
  mappingHow,
  monthName,
  objectKindLabel,
  overlapNotice,
  platformNamer,
  platformUnattributed,
  reachNote,
  reachRows,
  restatementNotice,
  spendSourceRows,
  staleNote,
  statusPill,
  suggestionChip,
  tokenExpiry,
  worstStatus,
  impressionRows,
  canResync,
  IMPORT_REFRESH_MS,
} from './import-model';
import type {
  AdAccount,
  AdConnector,
  AdObject,
  AdUnattributed,
  ImportOverlap,
  ImportReach,
  ImportSource,
  SpendEntry,
  SpendSummary,
} from './types';

const NOW = new Date('2026-10-20T10:00:00Z');

const account = (over: Partial<AdAccount> = {}): AdAccount => ({
  id: 'acc-1',
  platform: 'meta',
  platform_account_id: '1204411',
  name: 'Acme Growth EU',
  currency: 'USD',
  status: 'active',
  status_detail: '',
  timezone: 'UTC',
  project_id: 'proj-1',
  backfill_from: null,
  last_success_at: null,
  token_expires_at: null,
  ...over,
});

const connector = (over: Partial<AdConnector> = {}): AdConnector => ({
  provider: 'meta_ads',
  name: 'Meta Ads',
  platform: 'meta',
  installed: true,
  connected: true,
  ...over,
});

const unattributed = (over: Partial<AdUnattributed> = {}): AdUnattributed => ({
  platform: 'meta',
  month: '2026-10',
  amount: { amount_minor: 41200, currency: 'USD' },
  objects: 3,
  ...over,
});

const object = (over: Partial<AdObject> = {}): AdObject => ({
  id: 'obj-1',
  account_id: 'acc-1',
  platform: 'meta',
  platform_object_id: '9001',
  kind: 'campaign',
  name: 'Spring launch | prospecting',
  state: 'unmapped',
  campaign: null,
  how: null,
  ignore_reason: null,
  parent_id: null,
  parent_name: null,
  spend_30d: null,
  first_seen_at: '2026-09-29T00:00:00Z',
  last_seen_at: '2026-10-19T00:00:00Z',
  utm_values: [],
  suggestion: null,
  ...over,
});

describe('status pills and the worst status', () => {
  it('labels every status of an ad account', () => {
    expect(statusPill('active')).toEqual({ label: 'On', variant: 'run' });
    expect(statusPill('off')).toEqual({ label: 'Off', variant: 'draft' });
    expect(statusPill('needs_reauth')).toEqual({ label: 'Reconnect needed', variant: 'reauth' });
    expect(statusPill('unavailable')).toEqual({ label: 'Unavailable', variant: 'bad' });
    expect(statusPill('blocked_currency')).toEqual({ label: 'Other currency', variant: 'bad' });
    expect(statusPill('needs_setup')).toEqual({ label: 'Needs setup', variant: 'reauth' });
  });

  it('shows an unknown status as its own words', () => {
    expect(statusPill('paused_by_platform')).toEqual({
      label: 'paused_by_platform',
      variant: 'draft',
    });
  });

  it('orders needs_reauth, unavailable, needs_setup, blocked_currency, active, off', () => {
    const of = (...statuses: string[]) => worstStatus(statuses.map((status) => ({ status })));
    expect(of('off', 'active', 'needs_reauth', 'unavailable')).toBe('needs_reauth');
    expect(of('off', 'active', 'unavailable', 'needs_setup')).toBe('unavailable');
    expect(of('off', 'blocked_currency', 'needs_setup')).toBe('needs_setup');
    expect(of('off', 'active', 'blocked_currency')).toBe('blocked_currency');
    expect(of('off', 'active')).toBe('active');
    expect(of('off', 'off')).toBe('off');
    expect(of()).toBeUndefined();
  });
});

describe('token expiry', () => {
  const expiring = (iso: string) => [account({ token_expires_at: iso })];

  it('is none when no account has a token date', () => {
    expect(tokenExpiry([account()], NOW)).toBeNull();
  });

  it('is none 15 days ahead and warns at 14 days', () => {
    expect(tokenExpiry(expiring('2026-11-04T00:00:00Z'), NOW)).toBeNull();
    expect(tokenExpiry(expiring('2026-11-03T00:00:00Z'), NOW)).toEqual({
      kind: 'soon',
      tone: 'warn',
      days: 14,
      expiresAt: '2026-11-03T00:00:00Z',
      text: 'Token expires Nov 3, in 14 days. Put a new token in Admin, Integrations before then.',
    });
  });

  it('warns on the day itself, in words', () => {
    expect(tokenExpiry(expiring('2026-10-20T23:00:00Z'), NOW)).toMatchObject({
      kind: 'soon',
      days: 0,
      tone: 'bad',
      text: 'Token expires today, Oct 20. Put a new token in Admin, Integrations before then.',
    });
  });

  it('is bad within three days and warn after', () => {
    expect(tokenExpiry(expiring('2026-10-23T00:00:00Z'), NOW)).toMatchObject({
      days: 3,
      tone: 'bad',
    });
    expect(tokenExpiry(expiring('2026-10-24T00:00:00Z'), NOW)).toMatchObject({
      days: 4,
      tone: 'warn',
    });
  });

  it('says expired from the day after the date', () => {
    expect(tokenExpiry(expiring('2026-10-19T09:00:00Z'), NOW)).toEqual({
      kind: 'expired',
      tone: 'bad',
      days: -1,
      expiresAt: '2026-10-19T09:00:00Z',
      text: 'Token expired Oct 19. Streams are paused and imported rows are marked stale.',
    });
  });

  it('takes the earliest date over the accounts', () => {
    const result = tokenExpiry(
      [
        account({ id: 'a', token_expires_at: '2026-11-30T00:00:00Z' }),
        account({ id: 'b', token_expires_at: '2026-10-25T00:00:00Z' }),
        account({ id: 'c', token_expires_at: null }),
      ],
      NOW,
    );
    expect(result).toMatchObject({ days: 5, expiresAt: '2026-10-25T00:00:00Z' });
  });

  it('reads a single day as "in 1 day"', () => {
    expect(tokenExpiry(expiring('2026-10-21T00:00:00Z'), NOW)?.text).toContain('in 1 day.');
  });
});

describe('connector cards', () => {
  it('draws a card for each platform of the connectors and the accounts', () => {
    const cards = connectorCards(
      [
        connector({ platform: 'meta', name: 'Meta Ads' }),
        connector({ provider: 'google_ads', platform: 'google', name: 'Google Ads' }),
      ],
      [account({ platform: 'meta' }), account({ id: 'g', platform: 'google' })],
      [],
      NOW,
    );
    expect(cards.map((c) => [c.platform, c.title, c.state])).toEqual([
      ['meta', 'Meta Ads', 'account'],
      ['google', 'Google Ads', 'account'],
    ]);
  });

  it('shows a platform with accounts and no connector row under its raw platform string', () => {
    const cards = connectorCards([], [account({ platform: 'tiktok' })], [], NOW);
    expect(cards).toHaveLength(1);
    expect(cards[0]).toMatchObject({ platform: 'tiktok', title: 'tiktok', state: 'account' });
  });

  it('takes the title from the connector name when listed', () => {
    const cards = connectorCards(
      [connector({ platform: 'tiktok', name: 'TikTok Ads' })],
      [account({ platform: 'tiktok' })],
      [],
      NOW,
    );
    expect(cards[0]?.title).toBe('TikTok Ads');
  });

  it('draws no card for a connector that is not installed and has no accounts', () => {
    const cards = connectorCards([connector({ installed: false, connected: false })], [], [], NOW);
    expect(cards).toEqual([]);
  });

  it('draws a connect card for an installed connector that is not connected', () => {
    const [card] = connectorCards([connector({ installed: true, connected: false })], [], [], NOW);
    expect(card).toMatchObject({
      platform: 'meta',
      title: 'Meta Ads',
      state: 'connect',
      total: 0,
      on: 0,
      pill: null,
      lastImport: null,
    });
    expect(CONNECT_TEXT).toBe('Connect in Admin, Integrations');
  });

  it('draws an account card for a connected connector even before any account is found', () => {
    const [card] = connectorCards([connector()], [], [], NOW);
    expect(card).toMatchObject({ state: 'account', total: 0, pill: null });
  });

  it('lets accounts win over "not connected" (a connection that was removed later)', () => {
    const [card] = connectorCards(
      [connector({ connected: false })],
      [account({ status: 'needs_reauth' })],
      [],
      NOW,
    );
    expect(card?.state).toBe('account');
  });

  it('counts accounts on, shows the worst status and the newest import', () => {
    const [card] = connectorCards(
      [connector()],
      [
        account({ id: 'a', status: 'active', last_success_at: '2026-10-19T03:00:00Z' }),
        account({ id: 'b', status: 'off', last_success_at: null }),
        account({ id: 'c', status: 'active', last_success_at: '2026-10-18T03:00:00Z' }),
      ],
      [],
      NOW,
    );
    expect(card).toMatchObject({
      on: 2,
      total: 3,
      worst: 'active',
      pill: { label: 'On', variant: 'run' },
      lastImport: '2026-10-19T03:00:00Z',
      staleSince: null,
      reconnect: false,
    });
  });

  it('labels stale data with the date of the last import, never zero', () => {
    const [card] = connectorCards(
      [connector({ platform: 'linkedin', name: 'LinkedIn Ads' })],
      [
        account({
          platform: 'linkedin',
          status: 'needs_reauth',
          status_detail: 'The token expired.',
          last_success_at: '2026-10-11T03:00:00Z',
          token_expires_at: '2026-10-18T00:00:00Z',
        }),
      ],
      [],
      NOW,
    );
    expect(card).toMatchObject({
      worst: 'needs_reauth',
      pill: { label: 'Reconnect needed', variant: 'reauth' },
      staleSince: '2026-10-11',
      reconnect: true,
      detail: 'The token expired.',
    });
    expect(card?.tokenExpiry?.kind).toBe('expired');
  });

  it('has no stale date when the worst account never imported', () => {
    const [card] = connectorCards(
      [connector()],
      [account({ status: 'unavailable', last_success_at: null })],
      [],
      NOW,
    );
    expect(card).toMatchObject({ staleSince: null, lastImport: null });
  });

  it('dates staleness from the affected accounts, not from a healthy one that imported later', () => {
    const [card] = connectorCards(
      [connector()],
      [
        account({ id: 'a', status: 'needs_reauth', last_success_at: '2026-10-01T03:00:00Z' }),
        account({ id: 'b', status: 'active', last_success_at: '2026-10-19T03:00:00Z' }),
        account({ id: 'c', status: 'unavailable', last_success_at: '2026-10-05T03:00:00Z' }),
        account({ id: 'd', status: 'unavailable', last_success_at: null }),
      ],
      [],
      NOW,
    );
    expect(card).toMatchObject({ staleSince: '2026-10-01', lastImport: '2026-10-19T03:00:00Z' });
  });

  it('shows the status detail of the worst account only', () => {
    const [card] = connectorCards(
      [connector()],
      [
        account({ id: 'a', status: 'active', status_detail: 'fine' }),
        account({ id: 'b', status: 'blocked_currency', status_detail: 'Billed in EUR.' }),
      ],
      [],
      NOW,
    );
    expect(card?.detail).toBe('Billed in EUR.');
  });

  it('attaches the latest month of unattributed spend of its platform', () => {
    const [card] = connectorCards(
      [connector()],
      [account()],
      [
        unattributed({ month: '2026-09', amount: { amount_minor: 99900, currency: 'USD' } }),
        unattributed({ month: '2026-10' }),
        unattributed({ platform: 'google', month: '2026-10' }),
      ],
      NOW,
    );
    expect(card?.unattributed).toEqual({
      platform: 'meta',
      month: '2026-10',
      amount: { amount_minor: 41200, currency: 'USD' },
      objects: 3,
    });
  });

  it('has no unattributed figure when the platform has none', () => {
    const [card] = connectorCards([connector()], [account()], [], NOW);
    expect(card?.unattributed).toBeNull();
  });
});

describe('the unattributed spend per platform', () => {
  it('takes the latest month of each platform and ignores older ones', () => {
    const rows = platformUnattributed([
      unattributed({ platform: 'meta', month: '2026-09' }),
      unattributed({ platform: 'meta', month: '2026-10' }),
      unattributed({ platform: 'google', month: '2026-09' }),
    ]);
    expect(rows.map((r) => [r.platform, r.month])).toEqual([
      ['meta', '2026-10'],
      ['google', '2026-09'],
    ]);
  });

  it('is empty for no rows', () => {
    expect(platformUnattributed([])).toEqual([]);
  });
});

describe('monthName', () => {
  it('spells the month of YYYY-MM, else gives the text back', () => {
    expect(monthName('2026-10')).toBe('October');
    expect(monthName('2026-01')).toBe('January');
    expect(monthName('soon')).toBe('soon');
  });
});

describe('the page state', () => {
  it('is none without any connector card', () => {
    expect(NO_CONNECTOR_TITLE).toBe('No ad connector is connected');
    expect(importPageState(connectorCards([], [], [], NOW))).toBe('none');
    expect(
      importPageState(
        connectorCards([connector({ installed: false, connected: false })], [], [], NOW),
      ),
    ).toBe('none');
  });

  it('is connect when connectors exist but no account does', () => {
    expect(
      importPageState(
        connectorCards([connector({ installed: true, connected: false })], [], [], NOW),
      ),
    ).toBe('connect');
    expect(importPageState(connectorCards([connector()], [], [], NOW))).toBe('connect');
  });

  it('is all-off when accounts exist and none is on', () => {
    expect(ALL_OFF_TITLE).toBe('No ad account is switched on');
    expect(
      importPageState(
        connectorCards(
          [connector()],
          [account({ status: 'off' }), account({ id: 'b', status: 'needs_reauth' })],
          [],
          NOW,
        ),
      ),
    ).toBe('all-off');
  });

  it('is ready when one account is on', () => {
    expect(
      importPageState(
        connectorCards(
          [connector()],
          [account({ status: 'off' }), account({ id: 'b', status: 'active' })],
          [],
          NOW,
        ),
      ),
    ).toBe('ready');
  });
});

describe('the mapping queue filters', () => {
  const list = [
    object({ id: '1', state: 'unmapped' }),
    object({ id: '2', state: 'ambiguous' }),
    object({ id: '3', state: 'mapped', campaign: 'MC-2', how: 'utm' }),
    object({ id: '4', state: 'ignored', ignore_reason: 'test' }),
    object({ id: '5', state: 'unmapped' }),
  ];
  const ids = (objects: AdObject[]) => objects.map((o) => o.id);

  it('lists the four filters in the mockup order', () => {
    expect(OBJECT_FILTERS).toEqual(['queue', 'mapped', 'ignored', 'all']);
  });

  it('puts unmapped and ambiguous in the queue', () => {
    expect(ids(filterObjects(list, 'queue'))).toEqual(['1', '2', '5']);
    expect(ids(filterObjects(list, 'mapped'))).toEqual(['3']);
    expect(ids(filterObjects(list, 'ignored'))).toEqual(['4']);
    expect(ids(filterObjects(list, 'all'))).toEqual(['1', '2', '3', '4', '5']);
  });

  it('counts each filter, an ignored object included', () => {
    expect(filterCounts(list)).toEqual({ queue: 3, mapped: 1, ignored: 1, all: 5 });
    expect(filterCounts([])).toEqual({ queue: 0, mapped: 0, ignored: 0, all: 0 });
  });
});

describe('object labels', () => {
  it('writes the suggestion chip and keeps the reason apart', () => {
    expect(
      suggestionChip(
        object({
          suggestion: {
            campaign: 'MC-4',
            reason: 'utm_campaign “mc-4” is the key MC-4 in another case',
          },
        }),
      ),
    ).toEqual({
      campaign: 'MC-4',
      text: 'Suggested MC-4',
      reason: 'utm_campaign “mc-4” is the key MC-4 in another case',
    });
    expect(suggestionChip(object({ suggestion: null }))).toBeNull();
    expect(suggestionChip(object())).toBeNull();
    const without = object();
    delete without.suggestion;
    expect(suggestionChip(without)).toBeNull();
  });

  it('explains an ambiguous object with its values', () => {
    expect(
      ambiguousText(object({ state: 'ambiguous', utm_values: ['pilot-ads', 'agents-night'] })),
    ).toBe('The ad carries two campaign slugs: pilot-ads, agents-night');
    expect(ambiguousText(object({ state: 'ambiguous', utm_values: ['a', 'b', 'c'] }))).toBe(
      'The ad carries 3 campaign slugs: a, b, c',
    );
    expect(ambiguousText(object({ state: 'ambiguous', utm_values: [] }))).toBe(
      'The ad carries more than one campaign slug',
    );
  });

  it('labels an ad set with the name of its ad campaign', () => {
    expect(objectKindLabel(object({ kind: 'campaign' }))).toBe('Campaign');
    expect(
      objectKindLabel(object({ kind: 'adset', parent_name: 'Spring launch | prospecting' })),
    ).toBe('Ad set of Spring launch | prospecting');
    expect(objectKindLabel(object({ kind: 'adset', parent_name: null }))).toBe('Ad set');
    expect(objectKindLabel(object({ kind: 'adset' }))).toBe('Ad set');
  });

  it('says how an object was mapped', () => {
    expect(mappingHow('manual')).toBe('by a person');
    expect(mappingHow('utm')).toBe('by utm_campaign');
    expect(mappingHow('naming')).toBe('by name');
    expect(mappingHow(null)).toBe('');
    expect(mappingHow('other')).toBe('other');
  });
});

describe('platform names', () => {
  it('uses the connector name and falls back to the raw platform', () => {
    const name = platformNamer([connector({ platform: 'meta', name: 'Meta Ads' })]);
    expect(name('meta')).toBe('Meta Ads');
    expect(name('snapchat')).toBe('snapchat');
  });
});

// ---- the campaign page ---------------------------------------------------------------------

const entry = (over: Partial<SpendEntry>): SpendEntry =>
  ({
    id: 'e-1',
    date: '2026-10-08',
    amount: { amount_minor: 50000, currency: 'USD' },
    channel: 'linkedin',
    note: '',
    source: 'manual',
    ...over,
  }) as SpendEntry;

const summary = (items: SpendEntry[], total = 100000): SpendSummary =>
  ({
    items,
    total: { amount_minor: total, currency: 'USD' },
    other_currency_rows: 0,
  }) as unknown as SpendSummary;

const source = (over: Partial<ImportSource> = {}): ImportSource => ({
  platform: 'meta',
  spend: { amount_minor: 80000, currency: 'USD' },
  impressions: 188000,
  clicks: 1460,
  first_day: '2026-10-06',
  imported_through: '2026-10-19',
  stale_since: null,
  objects: 1,
  status: 'active',
  pending_restatements: 0,
  ...over,
});

describe('manual spend and locked rows', () => {
  it('sums the manual entries only, in the company currency', () => {
    const s = summary([
      entry({ id: '1', amount: { amount_minor: 30000, currency: 'USD' } }),
      entry({ id: '2', amount: { amount_minor: 20000, currency: 'USD' } }),
      entry({ id: '3', source: 'import', amount: { amount_minor: 80000, currency: 'USD' } }),
      entry({ id: '4', amount: { amount_minor: 9900, currency: 'EUR' } }),
    ]);
    expect(manualSpend(s)).toEqual({ amount_minor: 50000, currency: 'USD' });
  });

  it('is undefined (a dash) without manual entries', () => {
    expect(manualSpend(summary([entry({ source: 'import' })]))).toBeUndefined();
    expect(manualSpend(summary([]))).toBeUndefined();
  });

  it('locks every entry that is not manual', () => {
    expect(isImportedEntry({ source: 'import' })).toBe(true);
    expect(isImportedEntry({ source: 'manual' })).toBe(false);
  });
});

describe('imported through, stale and restated', () => {
  it('writes the last day read', () => {
    expect(importedThroughText(source())).toBe('Imported through Oct 19');
    expect(importedThroughText(source({ imported_through: null }))).toBeNull();
  });

  it('writes a stale note from the status', () => {
    expect(staleNote(source())).toBeNull();
    expect(staleNote(source({ stale_since: '2026-10-11', status: 'needs_reauth' }))).toBe(
      'Stale since Oct 11: the token needs to be renewed',
    );
    expect(staleNote(source({ stale_since: '2026-10-11', status: 'unavailable' }))).toBe(
      'Stale since Oct 11: the platform did not answer',
    );
  });

  it('says what is wrong with a platform whatever its stale date', () => {
    expect(staleNote(source({ stale_since: null, status: 'needs_reauth' }))).toBe(
      'The token needs to be renewed',
    );
    expect(staleNote(source({ stale_since: null, status: 'unavailable' }))).toBe(
      'The platform did not answer',
    );
    expect(staleNote(source({ status: 'blocked_currency' }))).toBe(
      'Nothing is imported: the account is billed in another currency than the company',
    );
    expect(staleNote(source({ status: 'needs_setup' }))).toBe(
      'Nothing is imported: the account needs setup in Admin, Integrations',
    );
    expect(staleNote(source({ status: 'off' }))).toBeNull();
  });

  it('puts the status note on the source row even when nothing was ever imported', () => {
    const rows = spendSourceRows(
      summary([]),
      { sources: [source({ imported_through: null, stale_since: null, status: 'needs_setup' })] },
      (p) => p,
    );
    expect(rows[1]?.stale).toBe(
      'Nothing is imported: the account needs setup in Admin, Integrations',
    );
  });

  it('offers Resync only for an account that is on', () => {
    expect(canResync('active')).toBe(true);
    for (const status of ['off', 'needs_reauth', 'unavailable', 'blocked_currency', 'needs_setup'])
      expect(canResync(status)).toBe(false);
  });

  it('refreshes the import reads once a minute', () => {
    expect(IMPORT_REFRESH_MS).toBe(60_000);
  });

  it('counts restated days that wait for a person', () => {
    expect(restatementNotice(source())).toBeNull();
    expect(restatementNotice(source({ pending_restatements: 3 }))).toBe(
      '3 restated days wait for a person to apply them',
    );
    expect(restatementNotice(source({ pending_restatements: 1 }))).toBe(
      '1 restated day waits for a person to apply it',
    );
  });
});

describe('the by-source rows', () => {
  const name = platformNamer([connector()]);

  it('lists the manual row first and then one row per platform', () => {
    const rows = spendSourceRows(
      summary([entry({ amount: { amount_minor: 50000, currency: 'USD' } })]),
      { sources: [source(), source({ platform: 'google', objects: 2 })] },
      name,
    );
    expect(rows.map((r) => [r.key, r.label, r.manual])).toEqual([
      ['manual', 'Manual entries', true],
      ['meta', 'Meta Ads', false],
      ['google', 'google', false],
    ]);
    expect(rows[0]).toMatchObject({ spend: { amount_minor: 50000, currency: 'USD' } });
    expect(rows[1]).toMatchObject({
      impressions: 188000,
      clicks: 1460,
      objects: 1,
      through: 'Imported through Oct 19',
    });
    expect(rows[2]).toMatchObject({ objects: 2 });
  });

  it('has only the manual row when nothing was imported', () => {
    expect(spendSourceRows(summary([]), { sources: [] }, name)).toHaveLength(1);
  });
});

describe('the reach and impression rows', () => {
  const name = platformNamer([connector()]);
  const reach = (over: Partial<ImportReach> = {}): ImportReach => ({
    platform: 'meta',
    object: 'Pilot retargeting',
    kind: 'campaign',
    window_from: '2026-10-06',
    window_to: '2026-10-19',
    reach: 44100,
    approximate: false,
    available: true,
    reason: null,
    ...over,
  });
  const campaign = { start: '2026-10-06', end: '2026-11-20' };

  it('prints one row per object, never summed, labelled platform-reported', () => {
    const rows = reachRows(
      [reach(), reach({ object: 'Other ad', reach: 1000 })],
      campaign,
      name,
      NOW,
    );
    expect(rows).toHaveLength(2);
    expect(rows[0]).toEqual({
      key: 'meta:Pilot retargeting:2026-10-06:2026-10-19',
      label: 'Meta Ads reach',
      value: 44100,
      valueText: '44,100',
      note: 'Pilot retargeting · platform-reported, Oct 6 to Oct 19',
      available: true,
    });
    expect(rows[1]).toMatchObject({ value: 1000 });
  });

  it('marks an approximate figure', () => {
    const [row] = reachRows([reach({ approximate: true })], campaign, name, NOW);
    expect(row?.note).toBe('Pilot retargeting · platform-reported, approximate, Oct 6 to Oct 19');
  });

  it('prints an unavailable row for an ad set override', () => {
    const [row] = reachRows(
      [reach({ available: false, reach: 0, reason: 'ad_set_override' })],
      campaign,
      name,
      NOW,
    );
    expect(row).toMatchObject({
      available: false,
      value: null,
      valueText: 'Unavailable',
      label: 'Meta Ads reach, rest of the ad campaign: unavailable',
      note: 'Pilot retargeting · an ad set of this ad campaign feeds another campaign, so the rest has no reach figure',
    });
  });

  it('adds "latest 92 days" only for a 92-day window of a longer campaign', () => {
    // 2026-07-21 to 2026-10-20 is 92 days counting both ends.
    const window = { window_from: '2026-07-21', window_to: '2026-10-20' };
    expect(reachNote(reach(window), { start: '2026-05-01', end: null }, NOW)).toBe(
      'Pilot retargeting · platform-reported, latest 92 days (Jul 21 to Oct 20)',
    );
    // The campaign is exactly as long as the window: show the bounds only.
    expect(reachNote(reach(window), { start: '2026-07-21', end: '2026-10-20' }, NOW)).toBe(
      'Pilot retargeting · platform-reported, Jul 21 to Oct 20',
    );
    // A 91-day window is just a window.
    expect(
      reachNote(
        reach({ window_from: '2026-07-22', window_to: '2026-10-20' }),
        { start: '2026-05-01', end: null },
        NOW,
      ),
    ).toBe('Pilot retargeting · platform-reported, Jul 22 to Oct 20');
    // An open campaign counts up to today.
    expect(reachNote(reach(window), { start: '2026-10-01', end: null }, NOW)).toBe(
      'Pilot retargeting · platform-reported, Jul 21 to Oct 20',
    );
    // A campaign with no start gives no claim.
    expect(reachNote(reach(window), { start: null, end: null }, NOW)).toBe(
      'Pilot retargeting · platform-reported, Jul 21 to Oct 20',
    );
  });

  it('prints impressions per platform and says when a platform gives no reach', () => {
    const rows = impressionRows(
      {
        sources: [source(), source({ platform: 'google', impressions: 96000 })],
        reach: [reach()],
      },
      name,
    );
    expect(rows).toEqual([
      {
        key: 'meta',
        label: 'Meta Ads impressions',
        value: 188000,
        valueText: '188,000',
        note: 'Platform-reported',
      },
      {
        key: 'google',
        label: 'google impressions',
        value: 96000,
        valueText: '96,000',
        note: 'Platform-reported; no reach figure',
      },
    ]);
  });

  it('never claims a platform reports impressions only; an unavailable reach row says so', () => {
    const rows = impressionRows(
      {
        sources: [source(), source({ platform: 'google' })],
        reach: [reach({ available: false, reason: 'ad_set_override', reach: 0 })],
      },
      name,
    );
    expect(rows.map((r) => r.note)).toEqual([
      'Platform-reported; no reach figure for the rest of the ad campaign',
      'Platform-reported; no reach figure',
    ]);
    expect(rows.some((r) => r.note.includes('impressions only'))).toBe(false);
  });
});

describe('the overlap notice', () => {
  it('names the platform and the day', () => {
    const overlap: ImportOverlap = {
      entry_id: 'e-1',
      amount: { amount_minor: 50000, currency: 'USD' },
      channel: 'linkedin',
      date: '2026-10-08',
      platform: 'linkedin',
    };
    const name = platformNamer([connector({ platform: 'linkedin', name: 'LinkedIn Ads' })]);
    expect(overlapNotice(overlap, name)).toBe(
      'A hand entry of $500 on Oct 8 (LinkedIn Ads) overlaps LinkedIn Ads spend imported for the same dates. Counting both would double the cost.',
    );
  });
});
