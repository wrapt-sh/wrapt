import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { http, HttpResponse } from 'msw';
import { cleanup, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { IMPORT_REFRESH_MS } from '../../import-model';
import type { AdAccount, AdConnector, AdObject, AdUnattributed, Campaign } from '../../types';
import {
  installServer,
  lastSearch,
  makeCampaign,
  navigate,
  page,
  requestsTo,
  respondWith,
  runAxe,
  seen,
  server,
  viewer,
  type Reply,
  type Seen,
} from '../test-kit';

const holder = vi.hoisted(() => ({ client: undefined as QueryClient | undefined }));

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('../test-kit');
  const original = await importOriginal<Record<string, unknown>>();
  return {
    ...kit.sdkMock({
      ...original,
      // The real chip is a router link; a plain anchor keeps the page testable.
      EntityChip: ({ refId, title }: { refId: string; title?: string }) => (
        <a href={`/r/${refId}`}>{title ? `${refId} ${title}` : refId}</a>
      ),
    }),
    // Writes refresh the reads for real, so a screen shows what the server now says.
    invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
      holder.client?.invalidateQueries(filters) ?? Promise.resolve(),
  };
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('../test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { ImportPage } = await import('./ImportPage');

installServer();
afterEach(cleanup);

// ---- fixtures ----------------------------------------------------------------------------

const DAY_MS = 86_400_000;
const todayDay = new Date().toISOString().slice(0, 10);
const day = (n: number): string =>
  new Date(Date.parse(`${todayDay}T00:00:00Z`) + n * DAY_MS).toISOString().slice(0, 10);
const stamp = (n: number): string => `${day(n)}T03:00:00Z`;
const uuid = (prefix: string, n: number): string =>
  `0198c0${prefix}0-0000-7000-8000-${n.toString(16).padStart(12, '0')}`;
const usd = (dollars: number) => ({ amount_minor: dollars * 100, currency: 'USD' });

const account = (n: number, over: Partial<AdAccount> = {}): AdAccount => ({
  id: uuid('a', n),
  project_id: uuid('f', 1),
  platform: 'meta',
  platform_account_id: `12044${String(n)}`,
  name: `Acme Account ${String(n)}`,
  currency: 'USD',
  timezone: 'UTC',
  status: 'active',
  status_detail: '',
  backfill_from: null,
  last_success_at: stamp(-1),
  token_expires_at: null,
  ...over,
});

const object = (n: number, over: Partial<AdObject> = {}): AdObject => ({
  id: uuid('b', n),
  account_id: uuid('a', 1),
  platform: 'meta',
  platform_object_id: `9900${String(n)}`,
  kind: 'campaign',
  name: `Ad campaign ${String(n)}`,
  parent_id: null,
  parent_name: null,
  state: 'unmapped',
  campaign: null,
  how: null,
  ignore_reason: null,
  spend_30d: usd(100 * n),
  first_seen_at: stamp(-40),
  last_seen_at: stamp(-1),
  utm_values: [],
  suggestion: null,
  ...over,
});

const CONNECTORS: AdConnector[] = [
  { provider: 'meta_ads', name: 'Meta Ads', platform: 'meta', installed: true, connected: true },
  {
    provider: 'google_ads',
    name: 'Google Ads',
    platform: 'google',
    installed: true,
    connected: true,
  },
];

interface Db {
  connectors: AdConnector[];
  accounts: AdAccount[];
  objects: AdObject[];
  unattributed: AdUnattributed[];
  campaigns: Campaign[];
  /** Fails the unattributed-spend read while true. */
  failUnattributed?: boolean;
  /** Campaigns served per page by `GET /campaigns` (default: all of them in one page). */
  pageSize?: number;
  /** Answers a write instead of the default, when it returns a reply. */
  refuse?: (request: Seen) => Reply | undefined;
}

const QUEUE = ['unmapped', 'ambiguous'];

function serve(db: Db): void {
  respondWith((request) => {
    const { method, path, params, body } = request;
    const refused = method === 'GET' ? undefined : db.refuse?.(request);
    if (refused) return refused;
    if (method === 'GET' && path === '/api/v1/campaigns/import/connectors')
      return { body: { items: db.connectors } };
    if (method === 'GET' && path === '/api/v1/campaigns/import/accounts')
      return { body: { items: db.accounts } };
    if (method === 'GET' && path === '/api/v1/campaigns/import/unattributed')
      return db.failUnattributed === true
        ? { status: 500, body: { code: 'internal', title: 'Internal error', status: 500 } }
        : { body: { items: db.unattributed } };
    if (method === 'GET' && path === '/api/v1/campaigns/import/objects') {
      const state = params.get('state') ?? 'queue';
      const items = db.objects.filter((o) =>
        state === 'all' ? true : state === 'queue' ? QUEUE.includes(o.state) : o.state === state,
      );
      return { body: { items, truncated: false } };
    }
    if (method === 'PATCH' && path.startsWith('/api/v1/campaigns/import/accounts/')) {
      const target = db.accounts.find((a) => path.endsWith(a.id));
      const patch = body as { status?: 'on' | 'off' };
      if (!target) return { status: 404, body: { code: 'not_found', title: 'Not found' } };
      target.status = patch.status === 'on' ? 'active' : 'off';
      return { body: target };
    }
    if (method === 'PATCH' && path.startsWith('/api/v1/campaigns/import/objects/')) {
      const target = db.objects.find((o) => path.endsWith(o.id));
      const patch = body as { campaign?: string | null; ignored?: boolean; ignore_reason?: string };
      if (!target) return { status: 404, body: { code: 'not_found', title: 'Not found' } };
      if (patch.campaign !== undefined && patch.campaign !== null) {
        Object.assign(target, { state: 'mapped', campaign: patch.campaign, how: 'manual' });
      } else if (patch.ignored === true) {
        Object.assign(target, { state: 'ignored', ignore_reason: patch.ignore_reason ?? null });
      } else if (patch.ignored === false) {
        Object.assign(target, { state: 'unmapped', ignore_reason: null });
      }
      return { body: target };
    }
    if (method === 'POST' && path.endsWith(':resync'))
      return { status: 202, body: { id: uuid('c', 1), status: 'requested' } };
    if (method === 'GET' && path === '/api/v1/campaigns') {
      // Bare words of `q` match the key or the name; `limit` and `cursor` page the rest.
      const words = (params.get('q') ?? '')
        .split(/\s+/)
        .filter((w) => w !== '' && !w.includes(':'));
      const hits = db.campaigns.filter((c) =>
        words.every((w) => `${c.key} ${c.name}`.toLowerCase().includes(w.toLowerCase())),
      );
      const size = db.pageSize ?? hits.length;
      const from = Number(params.get('cursor') ?? 0);
      const end = from + size;
      return { body: page(hits.slice(from, end), end < hits.length ? String(end) : null) };
    }
    if (method === 'POST' && path === '/api/v1/campaigns') {
      const created = makeCampaign('MC-9', {
        name: (body as { name: string }).name,
        status: 'draft',
      });
      db.campaigns.push(created);
      return { status: 201, body: created };
    }
    return { status: 404, body: { code: 'not_found', title: `Unexpected ${method} ${path}` } };
  });
}

const OPEN_CAMPAIGNS = (): Campaign[] => [
  makeCampaign('MC-4', { name: 'Agents night' }),
  makeCampaign('MC-7', { name: 'Spring launch' }),
];

/** A connected Meta account that is on, one that is off, a Google one in another currency. */
const standardDb = (over: Partial<Db> = {}): Db => ({
  connectors: CONNECTORS,
  accounts: [
    account(1, { name: 'Acme Growth EU' }),
    account(2, { name: 'Acme Dev Tools', status: 'off', last_success_at: null }),
    account(3, {
      name: 'Acme Brand EU',
      platform: 'google',
      platform_account_id: '318-204-9001',
      currency: 'EUR',
      status: 'blocked_currency',
      status_detail: 'This account is billed in EUR and the company currency is USD.',
      last_success_at: null,
    }),
  ],
  objects: [
    object(1, { name: 'Spring launch | prospecting' }),
    object(2, {
      name: 'Agents night teaser',
      utm_values: ['mc-4'],
      suggestion: {
        campaign: 'MC-4',
        reason: 'utm_campaign “mc-4” is the key MC-4 in another case',
      },
    }),
    object(3, {
      name: 'Retargeting | webinar attendees',
      kind: 'adset',
      parent_name: 'Spring launch | prospecting',
      state: 'ambiguous',
      utm_values: ['spring-launch', 'agents-night'],
    }),
    object(4, {
      name: 'Brand search',
      state: 'mapped',
      campaign: 'MC-7',
      how: 'utm',
      spend_30d: null,
    }),
    object(5, { name: 'Internal test', state: 'ignored', ignore_reason: 'internal test' }),
  ],
  unattributed: [{ platform: 'meta', month: day(-1).slice(0, 7), amount: usd(1030), objects: 3 }],
  campaigns: OPEN_CAMPAIGNS(),
  ...over,
});

function renderPage(db: Db) {
  serve(db);
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
  holder.client = client;
  return render(<ImportPage />, {
    wrapper: ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    ),
  });
}

const rowOf = async (name: string): Promise<HTMLElement> => {
  const row = (await screen.findByText(name)).closest('tr');
  if (row === null) throw new Error(`no row for ${name}`);
  return row;
};

const nth = <T,>(list: readonly T[], index: number): T => {
  const item = list[index];
  if (item === undefined) throw new Error(`no item ${String(index)}`);
  return item;
};

// ---- page states -------------------------------------------------------------------------

describe('Ad import: page states', () => {
  it('shows the no-connector state, points to Admin, Plugins and asks for no objects', async () => {
    const user = userEvent.setup();
    renderPage(standardDb({ connectors: [], accounts: [], objects: [], unattributed: [] }));
    expect(await screen.findByText('No ad connector is connected')).toBeInTheDocument();
    expect(screen.getByRole('heading', { name: 'Ad import' })).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Mapping queue' })).not.toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Ad accounts' })).not.toBeInTheDocument();
    expect(requestsTo('GET', '/api/v1/campaigns/import/objects')).toHaveLength(0);
    await user.click(screen.getByRole('link', { name: 'Admin, Plugins' }));
    expect(navigate).toHaveBeenCalledWith({
      to: '/admin/$section',
      params: { section: 'plugins' },
    });
  });

  it('makes the requests of the page and no other', async () => {
    renderPage(standardDb());
    await screen.findByRole('heading', { name: 'Mapping queue' });
    const paths = new Set(seen.map((r) => `${r.method} ${r.path}`));
    expect(paths).toEqual(
      new Set([
        'GET /api/v1/campaigns/import/connectors',
        'GET /api/v1/campaigns/import/accounts',
        'GET /api/v1/campaigns/import/unattributed',
        'GET /api/v1/campaigns/import/objects',
      ]),
    );
    expect(requestsTo('GET', '/api/v1/campaigns/import/objects')[0]?.params.get('state')).toBe(
      'queue',
    );
  });

  it('shows an installed, not connected connector as a card with a link to Integrations', async () => {
    const user = userEvent.setup();
    renderPage(
      standardDb({
        connectors: [
          {
            provider: 'google_ads',
            name: 'Google Ads',
            platform: 'google',
            installed: true,
            connected: false,
          },
        ],
        accounts: [],
        objects: [],
        unattributed: [],
      }),
    );
    const card = await screen.findByRole('region', { name: 'Google Ads' });
    expect(within(card).getByText(/installed but not connected/i)).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Ad accounts' })).not.toBeInTheDocument();
    await user.click(within(card).getByRole('link', { name: 'Connect in Admin, Integrations' }));
    expect(navigate).toHaveBeenCalledWith({
      to: '/admin/$section',
      params: { section: 'integrations' },
    });
  });

  it('tells a non-admin to ask an admin instead of linking to Admin', async () => {
    viewer.role = 'member';
    renderPage(
      standardDb({
        connectors: [
          {
            provider: 'google_ads',
            name: 'Google Ads',
            platform: 'google',
            installed: true,
            connected: false,
          },
        ],
        accounts: [],
      }),
    );
    const card = await screen.findByRole('region', { name: 'Google Ads' });
    expect(within(card).getByText(/An admin connects it/)).toBeInTheDocument();
    expect(screen.queryByRole('link', { name: /Admin/ })).not.toBeInTheDocument();
  });

  const allOff = (): Db => {
    const db = standardDb();
    db.accounts = db.accounts.slice(0, 2).map((a) => ({ ...a, status: 'off' }));
    db.accounts[0] = { ...nth(db.accounts, 0), last_success_at: null };
    return db;
  };

  it('shows "No ad account is switched on" and the switches to an admin', async () => {
    renderPage(allOff());
    expect(await screen.findByText('No ad account is switched on.')).toBeInTheDocument();
    expect(screen.getByRole('switch', { name: 'Import Acme Growth EU' })).toHaveAttribute(
      'aria-checked',
      'false',
    );
    expect(screen.getByRole('switch', { name: 'Import Acme Dev Tools' })).toBeInTheDocument();
  });

  it('shows a non-admin the same notice, no switch and a line that an admin chooses', async () => {
    viewer.role = 'member';
    renderPage(allOff());
    expect(await screen.findByText('No ad account is switched on.')).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Resync' })).not.toBeInTheDocument();
    expect(screen.getAllByText(/An admin chooses/).length).toBeGreaterThan(0);
  });

  it('goes back to the list by dropping the view from the URL', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    await user.click(await screen.findByRole('button', { name: '← All campaigns' }));
    expect(lastSearch({ view: 'import', status: 'live' })).toEqual({ status: 'live' });
  });
});

// ---- cards and accounts ------------------------------------------------------------------

describe('Ad import: connector cards', () => {
  it('shows the pill, accounts on, last import with a relative day and the unattributed total', async () => {
    renderPage(standardDb());
    const card = await screen.findByRole('region', { name: 'Meta Ads' });
    expect(within(card).getByText('On')).toBeInTheDocument();
    expect(within(card).getByText('1 of 2 accounts on')).toBeInTheDocument();
    expect(within(card).getByText(/yesterday/)).toBeInTheDocument();
    expect(within(card).getByText(/\$1,030/)).toBeInTheDocument();
    expect(within(card).getByText(/3 unmapped objects/)).toBeInTheDocument();
  });

  it('draws a card per platform with its own name and the worst status first', async () => {
    renderPage(standardDb());
    const card = await screen.findByRole('region', { name: 'Google Ads' });
    expect(within(card).getByText('Other currency')).toBeInTheDocument();
    expect(within(card).getByText('0 of 1 account on')).toBeInTheDocument();
    expect(within(card).getByText('Nothing imported yet')).toBeInTheDocument();
  });

  it('shows Reconnect needed, stale since and an expired token for a needs_reauth account', async () => {
    const db = standardDb();
    db.accounts = [
      account(5, {
        name: 'Acme B2B Ads',
        platform: 'linkedin',
        status: 'needs_reauth',
        status_detail: 'The token expired. Put a new token in Admin, Integrations, then resync.',
        last_success_at: stamp(-9),
        token_expires_at: stamp(-2),
      }),
    ];
    db.connectors = [
      {
        provider: 'linkedin_ads',
        name: 'LinkedIn Ads',
        platform: 'linkedin',
        installed: true,
        connected: true,
      },
    ];
    renderPage(db);
    const card = await screen.findByRole('region', { name: 'LinkedIn Ads' });
    expect(within(card).getByText('Reconnect needed')).toBeInTheDocument();
    expect(within(card).getByText(/Token expired/)).toBeInTheDocument();
    expect(within(card).getByText(/Stale since/)).toBeInTheDocument();
    expect(within(card).getByText(/9 days ago/)).toBeInTheDocument();
  });

  it('warns when the token expires in 3 days, and does not for 20', async () => {
    const db = standardDb();
    db.accounts[0] = { ...nth(db.accounts, 0), token_expires_at: stamp(3) };
    db.accounts[1] = { ...nth(db.accounts, 1), token_expires_at: stamp(20) };
    renderPage(db);
    const card = await screen.findByRole('region', { name: 'Meta Ads' });
    expect(within(card).getByText(/Token expires .*in 3 days/)).toBeInTheDocument();
  });

  it('shows no token line when the earliest expiry is far away', async () => {
    const db = standardDb();
    db.accounts[0] = { ...nth(db.accounts, 0), token_expires_at: stamp(40) };
    renderPage(db);
    const card = await screen.findByRole('region', { name: 'Meta Ads' });
    expect(within(card).queryByText(/Token expire/)).not.toBeInTheDocument();
  });
});

describe('Ad import: ad accounts', () => {
  it('lists name, platform, platform account id, status, currency and last import', async () => {
    renderPage(standardDb());
    const table = await screen.findByRole('table', { name: 'Ad accounts' });
    const row = within(table).getByText('Acme Growth EU').closest('tr');
    if (row === null) throw new Error('no row');
    expect(within(row).getByText('Meta Ads')).toBeInTheDocument();
    expect(within(row).getByText('120441')).toBeInTheDocument();
    expect(within(row).getByText('On')).toBeInTheDocument();
    expect(within(row).getByText('USD')).toBeInTheDocument();
    expect(within(row).getByText(/yesterday/)).toBeInTheDocument();
  });

  it('puts Resync before the switch for an active account and none on an off one', async () => {
    renderPage(standardDb());
    const table = await screen.findByRole('table', { name: 'Ad accounts' });
    const on = within(table).getByText('Acme Growth EU').closest('tr');
    const off = within(table).getByText('Acme Dev Tools').closest('tr');
    if (on === null || off === null) throw new Error('no row');
    const resync = within(on).getByRole('button', { name: 'Resync' });
    const toggle = within(on).getByRole('switch', { name: 'Import Acme Growth EU' });
    expect(resync.compareDocumentPosition(toggle) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(within(off).queryByRole('button', { name: 'Resync' })).not.toBeInTheDocument();
  });

  it('switches an account on: sends the PATCH and shows the account as on', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    const toggle = await screen.findByRole('switch', { name: 'Import Acme Dev Tools' });
    expect(toggle).toHaveAttribute('aria-checked', 'false');
    await user.click(toggle);
    await waitFor(() => {
      expect(requestsTo('PATCH', `/api/v1/campaigns/import/accounts/${uuid('a', 2)}`)).toHaveLength(
        1,
      );
    });
    expect(
      requestsTo('PATCH', `/api/v1/campaigns/import/accounts/${uuid('a', 2)}`)[0]?.body,
    ).toEqual({ status: 'on' });
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Import Acme Dev Tools' })).toHaveAttribute(
        'aria-checked',
        'true',
      );
    });
    expect(screen.getByRole('status')).toHaveTextContent('Acme Dev Tools is on');
    const card = screen.getByRole('region', { name: 'Meta Ads' });
    expect(within(card).getByText('2 of 2 accounts on')).toBeInTheDocument();
  });

  it('shows a non-admin the status as text and no control', async () => {
    viewer.role = 'member';
    renderPage(standardDb());
    const table = await screen.findByRole('table', { name: 'Ad accounts' });
    expect(within(table).getByText('Acme Dev Tools')).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Resync' })).not.toBeInTheDocument();
  });

  it('disables the switch of an account in another currency and says why', async () => {
    renderPage(standardDb());
    const toggle = await screen.findByRole('switch', { name: 'Import Acme Brand EU' });
    expect(toggle).toHaveAttribute('data-disabled');
    expect(toggle).toHaveAttribute('title', expect.stringMatching(/another currency/));
    expect(
      within(screen.getByRole('table', { name: 'Ad accounts' })).getByText(/billed in EUR/),
    ).toBeInTheDocument();
  });

  it('shows the 403 problem inline when the server refuses the switch', async () => {
    const user = userEvent.setup();
    const db = standardDb();
    db.refuse = () => ({
      status: 403,
      body: {
        code: 'forbidden',
        module_code: 'campaigns.not_admin',
        title: 'Forbidden',
        status: 403,
      },
    });
    renderPage(db);
    await user.click(await screen.findByRole('switch', { name: 'Import Acme Dev Tools' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Only an admin can do this.');
    expect(screen.getByRole('switch', { name: 'Import Acme Dev Tools' })).toHaveAttribute(
      'aria-checked',
      'false',
    );
  });

  it('asks for a resync and says so', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    const table = await screen.findByRole('table', { name: 'Ad accounts' });
    const row = within(table).getByText('Acme Growth EU').closest('tr');
    if (row === null) throw new Error('no row');
    await user.click(within(row).getByRole('button', { name: 'Resync' }));
    await waitFor(() => {
      expect(
        requestsTo('POST', `/api/v1/campaigns/import/accounts/${uuid('a', 1)}:resync`),
      ).toHaveLength(1);
    });
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Resync requested for Acme Growth EU',
    );
  });
});

// ---- the mapping queue -------------------------------------------------------------------

describe('Ad import: mapping queue', () => {
  it('lists the queue with spend, days seen, the suggestion and the ambiguous slugs', async () => {
    renderPage(standardDb());
    await screen.findByRole('heading', { name: 'Mapping queue' });
    const plain = await screen.findByText('Spring launch | prospecting');
    expect(plain.closest('tr')).toHaveTextContent('$100');
    expect(plain.closest('tr')).toHaveTextContent('No match');
    const suggested = await rowOf('Agents night teaser');
    expect(within(suggested).getByText('Suggested MC-4')).toBeInTheDocument();
    expect(
      within(suggested).getByText('utm_campaign “mc-4” is the key MC-4 in another case'),
    ).toBeInTheDocument();
    const ambiguous = await rowOf('Retargeting | webinar attendees');
    expect(within(ambiguous).getByText('Ambiguous')).toBeInTheDocument();
    expect(within(ambiguous).getByText(/spring-launch, agents-night/)).toBeInTheDocument();
    expect(
      within(ambiguous).getByText(/Ad set of Spring launch \| prospecting/),
    ).toBeInTheDocument();
    expect(within(ambiguous).getByText(/Meta Ads/)).toBeInTheDocument();
    expect(within(ambiguous).getByText(/Acme Growth EU/)).toBeInTheDocument();
    expect(screen.queryByText('Brand search')).not.toBeInTheDocument();
    expect(screen.queryByText('Internal test')).not.toBeInTheDocument();
  });

  it('shows a dash for no spend and the queue count in the filter', async () => {
    const db = standardDb();
    db.objects.push(object(6, { name: 'No spend yet', spend_30d: null }));
    renderPage(db);
    expect(await rowOf('No spend yet')).toHaveTextContent('–');
    expect(screen.getByRole('button', { name: 'Queue 4' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: 'Mapped' })).toBeInTheDocument();
  });

  it('switches the filter: Mapped shows the campaign chip and how, Ignored the reason', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    await screen.findByText('Agents night teaser');
    await user.click(screen.getByRole('button', { name: 'Mapped' }));
    const mapped = await rowOf('Brand search');
    expect(within(mapped).getByRole('link', { name: /MC-7/ })).toBeInTheDocument();
    expect(within(mapped).getByText('by utm_campaign')).toBeInTheDocument();
    expect(within(mapped).getByRole('button', { name: 'Remap…' })).toBeInTheDocument();
    expect(screen.queryByText('Agents night teaser')).not.toBeInTheDocument();
    expect(
      requestsTo('GET', '/api/v1/campaigns/import/objects').map((r) => r.params.get('state')),
    ).toContain('mapped');
    await user.click(screen.getByRole('button', { name: 'Ignored' }));
    const ignored = await rowOf('Internal test');
    expect(within(ignored).getByText('Ignored: internal test')).toBeInTheDocument();
    expect(within(ignored).getByRole('button', { name: 'Take back' })).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: /^All/ }));
    expect(await screen.findByText('Brand search')).toBeInTheDocument();
    expect(screen.getByText('Internal test')).toBeInTheDocument();
    expect(screen.getByText('Agents night teaser')).toBeInTheDocument();
  });

  it('says that nothing is waiting when the queue is empty', async () => {
    const db = standardDb();
    db.objects = [];
    renderPage(db);
    expect(
      await screen.findByText(
        'Nothing is waiting. Every imported ad campaign is mapped or ignored.',
      ),
    ).toBeInTheDocument();
  });

  it('maps through the dialog: the suggestion is prefilled, nothing is sent until Map', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    await user.click(
      within(await rowOf('Agents night teaser')).getByRole('button', { name: 'Map…' }),
    );
    const dialog = await screen.findByRole('dialog', { name: /Map “Agents night teaser”/ });
    expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 2)}`)).toHaveLength(0);
    const select = await within(dialog).findByRole('combobox', { name: 'Campaign (key or name)' });
    await waitFor(() => {
      expect(select).toHaveValue('MC-4');
    });
    expect(within(dialog).getByText(/Suggested MC-4/)).toBeInTheDocument();
    await user.selectOptions(select, 'MC-7');
    await user.click(within(dialog).getByRole('button', { name: 'Map' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 2)}`)).toHaveLength(
        1,
      );
    });
    expect(
      requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 2)}`)[0]?.body,
    ).toEqual({
      campaign: 'MC-7',
    });
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Mapped “Agents night teaser” to MC-7. The days already imported now belong to it',
    );
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    });
    expect(screen.queryByText('Agents night teaser')).not.toBeInTheDocument();
  });

  it('asks to choose a campaign when none is chosen and sends nothing', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    await user.click(
      within(await rowOf('Spring launch | prospecting')).getByRole('button', { name: 'Map…' }),
    );
    const dialog = await screen.findByRole('dialog');
    await user.click(within(dialog).getByRole('button', { name: 'Map' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'Choose the campaign to map it to.',
    );
    expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 1)}`)).toHaveLength(0);
  });

  it('shows a 403 inside the dialog and keeps it open', async () => {
    const user = userEvent.setup();
    const db = standardDb();
    db.refuse = (request) =>
      request.path.includes('/import/objects/')
        ? {
            status: 403,
            body: {
              code: 'forbidden',
              module_code: 'campaigns.forbidden',
              title: 'Forbidden',
              status: 403,
            },
          }
        : undefined;
    renderPage(db);
    await user.click(
      within(await rowOf('Agents night teaser')).getByRole('button', { name: 'Map…' }),
    );
    const dialog = await screen.findByRole('dialog');
    await within(dialog).findByRole('option', { name: 'MC-7 · Spring launch' });
    await user.click(within(dialog).getByRole('button', { name: 'Map' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'You can view this campaign but not change it.',
    );
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('shows the 409 of a closed campaign inside the dialog', async () => {
    const user = userEvent.setup();
    const db = standardDb();
    db.refuse = (request) =>
      request.path.includes('/import/objects/')
        ? {
            status: 409,
            body: {
              code: 'conflict',
              module_code: 'campaigns.closed',
              title: 'MC-4 is closed',
              status: 409,
            },
          }
        : undefined;
    renderPage(db);
    await user.click(
      within(await rowOf('Agents night teaser')).getByRole('button', { name: 'Map…' }),
    );
    const dialog = await screen.findByRole('dialog');
    await waitFor(() => {
      expect(within(dialog).getByRole('combobox')).toHaveValue('MC-4');
    });
    await user.click(within(dialog).getByRole('button', { name: 'Map' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent(
      'This campaign is closed and read-only.',
    );
  });

  it('lists only open campaigns in the dialog', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    await user.click(
      within(await rowOf('Agents night teaser')).getByRole('button', { name: 'Map…' }),
    );
    await screen.findByRole('dialog');
    await waitFor(() => {
      expect(requestsTo('GET', '/api/v1/campaigns').length).toBeGreaterThan(0);
    });
    const q = requestsTo('GET', '/api/v1/campaigns')[0]?.params.get('q') ?? '';
    expect(q).toContain('status:');
    expect(q).not.toContain('closed');
  });

  it('creates a draft from the object and then maps the object to it', async () => {
    const user = userEvent.setup();
    const db = standardDb();
    renderPage(db);
    await user.click(
      within(await rowOf('Spring launch | prospecting')).getByRole('button', {
        name: 'Create draft',
      }),
    );
    await waitFor(() => {
      expect(requestsTo('POST', '/api/v1/campaigns')).toHaveLength(1);
    });
    expect(requestsTo('POST', '/api/v1/campaigns')[0]?.body).toMatchObject({
      name: 'Spring launch: prospecting',
      type: 'paid_ads',
      start: day(-40),
      channels: ['meta ads'],
    });
    await waitFor(() => {
      expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 1)}`)).toHaveLength(
        1,
      );
    });
    expect(
      requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 1)}`)[0]?.body,
    ).toEqual({
      campaign: 'MC-9',
    });
    expect(await screen.findByRole('status')).toHaveTextContent('MC-9');
    expect(screen.getByRole('status')).toHaveTextContent('Spring launch | prospecting');
  });

  it('keeps the draft and says so when mapping it fails', async () => {
    const user = userEvent.setup();
    const db = standardDb();
    db.refuse = (request) =>
      request.path.includes('/import/objects/')
        ? {
            status: 403,
            body: {
              code: 'forbidden',
              module_code: 'campaigns.forbidden',
              title: 'No',
              status: 403,
            },
          }
        : undefined;
    renderPage(db);
    await user.click(
      within(await rowOf('Spring launch | prospecting')).getByRole('button', {
        name: 'Create draft',
      }),
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('MC-9');
    expect(alert).toHaveTextContent(/draft .* was created/i);
    expect(alert).toHaveTextContent('You can view this campaign but not change it.');
    expect(db.campaigns.some((c) => c.key === 'MC-9')).toBe(true);
  });

  it('shows the error when the draft cannot be created and maps nothing', async () => {
    const user = userEvent.setup();
    const db = standardDb();
    db.refuse = (request) =>
      request.method === 'POST'
        ? {
            status: 409,
            body: {
              code: 'conflict',
              module_code: 'campaigns.slug_taken',
              title: 'Taken',
              status: 409,
            },
          }
        : undefined;
    renderPage(db);
    await user.click(
      within(await rowOf('Spring launch | prospecting')).getByRole('button', {
        name: 'Create draft',
      }),
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'That slug is already used by another campaign.',
    );
    expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 1)}`)).toHaveLength(0);
  });

  it('needs a reason to ignore, then ignores and the object leaves the queue', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    await user.click(
      within(await rowOf('Spring launch | prospecting')).getByRole('button', { name: 'Ignore' }),
    );
    const dialog = await screen.findByRole('dialog', {
      name: /Ignore “Spring launch \| prospecting”\?/,
    });
    await user.click(within(dialog).getByRole('button', { name: 'Ignore' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('Say why it is ignored.');
    expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 1)}`)).toHaveLength(0);
    const reason = within(dialog).getByLabelText('Reason (required)');
    expect(reason).toHaveAttribute('maxlength', '500');
    await user.type(reason, 'internal test');
    await user.click(within(dialog).getByRole('button', { name: 'Ignore' }));
    await waitFor(() => {
      expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 1)}`)).toHaveLength(
        1,
      );
    });
    expect(
      requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 1)}`)[0]?.body,
    ).toEqual({
      ignored: true,
      ignore_reason: 'internal test',
    });
    await waitFor(() => {
      expect(screen.queryByText('Spring launch | prospecting')).not.toBeInTheDocument();
    });
    expect(screen.getByRole('status')).toHaveTextContent('Ignored “Spring launch | prospecting”');
  });

  it('takes an ignored object back into the queue', async () => {
    const user = userEvent.setup();
    renderPage(standardDb());
    await screen.findByText('Agents night teaser');
    await user.click(screen.getByRole('button', { name: 'Ignored' }));
    await user.click(
      within(await rowOf('Internal test')).getByRole('button', { name: 'Take back' }),
    );
    await waitFor(() => {
      expect(requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 5)}`)).toHaveLength(
        1,
      );
    });
    expect(
      requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 5)}`)[0]?.body,
    ).toEqual({
      ignored: false,
    });
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Took back “Internal test” into the queue',
    );
  });

  it('shows a 403 of a take back on the page', async () => {
    const user = userEvent.setup();
    const db = standardDb();
    db.refuse = () => ({
      status: 403,
      body: { code: 'forbidden', module_code: 'campaigns.forbidden', title: 'No', status: 403 },
    });
    renderPage(db);
    await screen.findByText('Agents night teaser');
    await user.click(screen.getByRole('button', { name: 'Ignored' }));
    await user.click(
      within(await rowOf('Internal test')).getByRole('button', { name: 'Take back' }),
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'You can view this campaign but not change it.',
    );
  });
});

// ---- names, never ids --------------------------------------------------------------------

describe('Ad import: names, never ids', () => {
  const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/i;

  it('shows no uuid anywhere in the page, in any filter', async () => {
    const user = userEvent.setup();
    const { container } = renderPage(standardDb());
    await screen.findByText('Agents night teaser');
    expect(container.textContent).not.toMatch(UUID);
    for (const name of [/^Mapped/, /^Ignored/, /^All/]) {
      await user.click(screen.getByRole('button', { name }));
      await waitFor(() => {
        expect(screen.getByRole('button', { name, pressed: true })).toBeInTheDocument();
      });
      expect(container.textContent).not.toMatch(UUID);
    }
  });

  it('has no critical or serious accessibility violation', async () => {
    const { container } = renderPage(standardDb());
    await screen.findByText('Agents night teaser');
    expect(await runAxe(container)).toEqual([]);
  });
});

// ---- unattributed read, polling, mapping picker, resync --------------------

const unattributedLine = (card: HTMLElement): HTMLElement => {
  const term = within(card).getByText('Unattributed');
  const line = term.nextElementSibling;
  if (!(line instanceof HTMLElement)) throw new Error('no unattributed value');
  return line;
};

describe('Ad import: the unattributed read', () => {
  it('says it is loading, never "None", while the read is pending', async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get('/api/v1/campaigns/import/unattributed', async () => {
        await gate;
        return HttpResponse.json({ items: [] });
      }),
    );
    try {
      renderPage(standardDb());
      const card = await screen.findByRole('region', { name: 'Meta Ads' });
      expect(unattributedLine(card)).toHaveTextContent('Loading');
      expect(within(card).queryByText('None')).not.toBeInTheDocument();
      release();
      await waitFor(() => {
        expect(unattributedLine(card)).toHaveTextContent('None');
      });
    } finally {
      release();
      server.resetHandlers();
    }
  });

  it('shows an error with Try again when the read fails, and "None" only after a real empty answer', async () => {
    const user = userEvent.setup();
    const db = standardDb({ failUnattributed: true, unattributed: [] });
    renderPage(db);
    const card = await screen.findByRole('region', { name: 'Meta Ads' });
    const line = await waitFor(() => {
      const found = unattributedLine(card);
      expect(found).toHaveTextContent('Could not load');
      return found;
    });
    expect(within(card).queryByText('None')).not.toBeInTheDocument();
    db.failUnattributed = false;
    await user.click(within(line).getByRole('button', { name: 'Try again' }));
    await waitFor(() => {
      expect(unattributedLine(card)).toHaveTextContent('None');
    });
  });
});

describe('Ad import: refresh while the page is open', () => {
  const asHidden = (hidden: boolean): void => {
    Object.defineProperty(document, 'visibilityState', {
      configurable: true,
      get: () => (hidden ? 'hidden' : 'visible'),
    });
    document.dispatchEvent(new Event('visibilitychange'));
  };
  afterEach(() => {
    vi.useRealTimers();
    asHidden(false);
  });
  const ACCOUNTS = '/api/v1/campaigns/import/accounts';

  it('reads the connectors, accounts, unattributed spend and objects again on an interval', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    renderPage(standardDb());
    await screen.findByRole('table', { name: 'Ad accounts' });
    const paths = [
      ACCOUNTS,
      '/api/v1/campaigns/import/connectors',
      '/api/v1/campaigns/import/unattributed',
      '/api/v1/campaigns/import/objects',
    ];
    const before = paths.map((p) => requestsTo('GET', p).length);
    await vi.advanceTimersByTimeAsync(IMPORT_REFRESH_MS);
    await vi.waitFor(() => {
      paths.forEach((p, i) => {
        expect(requestsTo('GET', p).length).toBeGreaterThan(before[i] ?? 0);
      });
    });
  });

  it('does not read in the background while the page is hidden', async () => {
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
    renderPage(standardDb());
    await screen.findByRole('table', { name: 'Ad accounts' });
    asHidden(true);
    const before = requestsTo('GET', ACCOUNTS).length;
    await vi.advanceTimersByTimeAsync(IMPORT_REFRESH_MS * 3);
    expect(requestsTo('GET', ACCOUNTS)).toHaveLength(before);
  });
});

describe('Ad import: the mapping picker', () => {
  const many = (): Campaign[] => [
    ...OPEN_CAMPAIGNS(),
    ...Array.from({ length: 30 }, (_, i) =>
      makeCampaign(`MC-${String(100 + i)}`, { name: `Filler campaign ${String(i)}` }),
    ),
    makeCampaign('MC-200', { name: 'Late autumn push' }),
  ];

  it('keeps a suggested campaign that is beyond the first page selected', async () => {
    const user = userEvent.setup();
    const db = standardDb({ campaigns: many(), pageSize: 10 });
    const target = db.objects.find((o) => o.name === 'Agents night teaser');
    if (target === undefined) throw new Error('no object');
    target.suggestion = { campaign: 'MC-200', reason: 'utm_campaign matches' };
    renderPage(db);
    await user.click(
      within(await rowOf('Agents night teaser')).getByRole('button', { name: 'Map…' }),
    );
    const dialog = await screen.findByRole('dialog');
    const select = await within(dialog).findByRole('combobox', { name: 'Campaign (key or name)' });
    await within(dialog).findByRole('option', { name: /MC-4 ·/ });
    expect(select).toHaveValue('MC-200');
    await user.click(within(dialog).getByRole('button', { name: 'Map' }));
    await waitFor(() => {
      expect(
        requestsTo('PATCH', `/api/v1/campaigns/import/objects/${uuid('b', 2)}`)[0]?.body,
      ).toEqual({ campaign: 'MC-200' });
    });
  });

  it('searches by key or name on the server and loads more pages', async () => {
    const user = userEvent.setup();
    renderPage(standardDb({ campaigns: many(), pageSize: 10 }));
    await user.click(
      within(await rowOf('Spring launch | prospecting')).getByRole('button', { name: 'Map…' }),
    );
    const dialog = await screen.findByRole('dialog');
    await within(dialog).findByRole('option', { name: /MC-4 ·/ });
    expect(within(dialog).queryByRole('option', { name: /MC-200/ })).not.toBeInTheDocument();
    for (let i = 0; i < 3; i += 1) {
      await user.click(await within(dialog).findByRole('button', { name: 'Load more' }));
      const expected = Math.min(10 * (i + 2), 33) + 1;
      await waitFor(() => {
        expect(within(dialog).getAllByRole('option')).toHaveLength(expected);
      });
    }
    expect(within(dialog).getByRole('option', { name: /MC-200/ })).toBeInTheDocument();
    expect(within(dialog).queryByRole('button', { name: 'Load more' })).not.toBeInTheDocument();
    await user.type(within(dialog).getByRole('searchbox', { name: 'Search campaigns' }), 'autumn');
    await waitFor(() => {
      expect(
        requestsTo('GET', '/api/v1/campaigns').some((r) =>
          (r.params.get('q') ?? '').includes('autumn'),
        ),
      ).toBe(true);
    });
    const select = within(dialog).getByRole('combobox', { name: 'Campaign (key or name)' });
    await waitFor(() => {
      expect(within(select).queryByRole('option', { name: /MC-4 ·/ })).not.toBeInTheDocument();
    });
    await user.selectOptions(select, 'MC-200');
    // The chosen campaign stays chosen when a new search no longer lists it.
    await user.clear(within(dialog).getByRole('searchbox', { name: 'Search campaigns' }));
    await user.type(within(dialog).getByRole('searchbox', { name: 'Search campaigns' }), 'spring');
    await waitFor(() => {
      expect(within(select).getByRole('option', { name: /MC-7 ·/ })).toBeInTheDocument();
    });
    expect(select).toHaveValue('MC-200');
  });
});

describe('Ad import: Resync of an account that needs a token', () => {
  it('disables Resync for needs_reauth and says to reconnect first', async () => {
    const db = standardDb();
    db.accounts = [
      account(5, {
        name: 'Acme B2B Ads',
        platform: 'linkedin',
        status: 'needs_reauth',
        status_detail: 'The token expired.',
        last_success_at: stamp(-9),
      }),
    ];
    db.connectors = [
      {
        provider: 'linkedin_ads',
        name: 'LinkedIn Ads',
        platform: 'linkedin',
        installed: true,
        connected: true,
      },
    ];
    renderPage(db);
    const table = await screen.findByRole('table', { name: 'Ad accounts' });
    const row = within(table).getByText('Acme B2B Ads').closest('tr');
    if (row === null) throw new Error('no row');
    const resync = within(row).getByRole('button', { name: 'Resync' });
    expect(resync).toBeDisabled();
    expect(resync).toHaveAttribute('title', expect.stringContaining('Admin, Integrations'));
    expect(within(row).getByText(/Put a new token in Admin, Integrations/)).toBeInTheDocument();
  });
});
