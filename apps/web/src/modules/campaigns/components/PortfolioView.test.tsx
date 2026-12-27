import { cleanup, fireEvent, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CampaignsSearch } from '../search-params';
import type {
  AdAccount,
  AdConnector,
  AdUnattributed,
  Portfolio,
  PortfolioFigures,
  PortfolioRow,
} from '../types';
import {
  installServer,
  lastSearch,
  renderWithQuery,
  requestsTo,
  respondWith,
  runAxe,
  seen,
} from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { PortfolioView } = await import('./PortfolioView');

installServer();
afterEach(cleanup);

const PATH = '/api/v1/campaigns/portfolio';
const SOFIA = { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' };
const usd = (cents: number) => ({ amount_minor: cents, currency: 'USD' });
const CAVEAT =
  'Influenced numbers are not additive across campaigns: a person can be influenced by several.';

const figures = (over: Partial<PortfolioFigures> = {}): PortfolioFigures => ({
  campaigns: 1,
  live: 1,
  spend: usd(120000),
  budget_planned: usd(400000),
  leads: 120,
  cost_per_lead: usd(1000),
  pipeline: usd(5000000),
  won: 3,
  goal_attainment: 0.82,
  ...over,
});

const row = (key: string, over: Partial<PortfolioRow> = {}): PortfolioRow => ({
  key,
  name: `Campaign ${key}`,
  type: 'paid_ads',
  status: 'live',
  owner: SOFIA,
  verdict: null,
  figures: figures(),
  ...over,
});

const portfolio = (rows: PortfolioRow[], over: Partial<Portfolio> = {}): Portfolio => ({
  from: null,
  to: null,
  currency: 'USD',
  totals: figures({ campaigns: rows.length, live: 1, leads: 200 }),
  by_type: [
    { type: 'paid_ads', figures: figures({ campaigns: 2, leads: 200 }) },
    { type: 'webinar', figures: figures({ campaigns: 1, leads: 50, spend: null }) },
  ],
  rows,
  caveat: CAVEAT,
  ...over,
});

const ACCOUNTS = '/api/v1/campaigns/import/accounts';
const UNATTRIBUTED = '/api/v1/campaigns/import/unattributed';
const CONNECTORS = '/api/v1/campaigns/import/connectors';

const adAccount = (over: Partial<AdAccount> = {}): AdAccount => ({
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
const unattributed = (over: Partial<AdUnattributed> = {}): AdUnattributed => ({
  platform: 'meta',
  month: '2026-10',
  amount: usd(103000),
  objects: 3,
  ...over,
});

/** The ad import reads the Portfolio's band makes: no accounts and nothing unattributed by default. */
interface Ads {
  accounts?: AdAccount[];
  unattributed?: AdUnattributed[];
  connectors?: AdConnector[];
}

const serve = (rows: PortfolioRow[], over: Partial<Portfolio> = {}, ads: Ads = {}) => {
  respondWith((request) => {
    if (request.path === ACCOUNTS) return { body: { items: ads.accounts ?? [] } };
    if (request.path === CONNECTORS) return { body: { items: ads.connectors ?? [] } };
    if (request.path === UNATTRIBUTED) return { body: { items: ads.unattributed ?? [] } };
    return { body: portfolio(rows, over) };
  });
};
const requested = (): string[] => seen.map((r) => `${r.method} ${r.path}`).sort();

const search = (over: Partial<CampaignsSearch> = {}): CampaignsSearch => ({ ...over });

describe('requests', () => {
  it('asks for the URL range and the server filters', async () => {
    serve([row('MC-1')]);
    renderWithQuery(
      <PortfolioView
        search={search({
          from: '2026-10-01',
          to: '2026-12-31',
          status: 'live',
          type: 'webinar,event',
          owner: '@me',
        })}
        onOpen={vi.fn()}
      />,
    );
    await screen.findByText('Campaign MC-1');
    const params = requestsTo('GET', PATH)[0]?.params;
    expect(params?.get('from')).toBe('2026-10-01');
    expect(params?.get('to')).toBe('2026-12-31');
    expect(params?.getAll('status')).toEqual(['live']);
    expect(params?.getAll('type')).toEqual(['webinar', 'event']);
    expect(params?.getAll('owner')).toEqual(['u-sofia']);
  });

  it('sends no range for an open range, and drops one that ends before it starts', async () => {
    serve([row('MC-1')]);
    renderWithQuery(
      <PortfolioView search={search({ from: '2026-12-01', to: '2026-10-01' })} onOpen={vi.fn()} />,
    );
    await screen.findByText('Campaign MC-1');
    const params = requestsTo('GET', PATH)[0]?.params;
    expect(params?.has('from')).toBe(false);
    expect(params?.has('to')).toBe(false);
  });

  it('never sends the channel or text filter, and says they do not apply', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search({ q: 'pilot' })} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    expect(requestsTo('GET', PATH)[0]?.params.has('q')).toBe(false);
    expect(screen.getByRole('note')).toHaveTextContent(
      'The text filter does not apply to the portfolio and is ignored.',
    );
  });
});

describe('date range in the URL', () => {
  it('shows the range from the URL in two date fields', async () => {
    serve([row('MC-1')]);
    renderWithQuery(
      <PortfolioView search={search({ from: '2026-10-01', to: '2026-12-31' })} onOpen={vi.fn()} />,
    );
    await screen.findByText('Campaign MC-1');
    expect(screen.getByLabelText('From')).toHaveValue('2026-10-01');
    expect(screen.getByLabelText('To')).toHaveValue('2026-12-31');
    expect(screen.getByLabelText('From')).toHaveAttribute('max', '2026-12-31');
    expect(screen.getByLabelText('To')).toHaveAttribute('min', '2026-10-01');
  });

  it('writes a changed end to the URL and keeps the other keys', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search({ from: '2026-10-01' })} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    fireEvent.change(screen.getByLabelText('To'), { target: { value: '2026-12-31' } });
    expect(lastSearch({ view: 'portfolio', from: '2026-10-01' })).toEqual({
      view: 'portfolio',
      from: '2026-10-01',
      to: '2026-12-31',
    });
  });

  it('clearing a field removes it from the URL', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search({ from: '2026-10-01' })} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    fireEvent.change(screen.getByLabelText('From'), { target: { value: '' } });
    expect(lastSearch({ view: 'portfolio', from: '2026-10-01' })).toEqual({ view: 'portfolio' });
  });

  it('counts the campaigns in the range', async () => {
    serve([row('MC-1'), row('MC-2')]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByText('2 campaigns')).toBeInTheDocument();
  });
});

describe('totals', () => {
  it('shows the six tiles from the server totals', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    const tile = (name: string) => within(screen.getByRole('group', { name }));
    expect(tile('Live campaigns').getByText('1')).toBeInTheDocument();
    expect(tile('Spend vs budget').getByText('$1,200')).toBeInTheDocument();
    expect(tile('Spend vs budget').getByText('of $4,000 planned (30%)')).toBeInTheDocument();
    expect(tile('Leads').getByText('200')).toBeInTheDocument();
    expect(tile('Cost per lead').getByText('$10')).toBeInTheDocument();
    expect(tile('Pipeline').getByText('$50,000')).toBeInTheDocument();
    expect(tile('Pipeline').getByText('3 won')).toBeInTheDocument();
    expect(tile('Goal attainment').getByText('82%')).toBeInTheDocument();
  });

  it('shows dashes, never zero, for amounts the server has none of', async () => {
    serve([row('MC-1')], {
      totals: figures({
        spend: null,
        budget_planned: null,
        cost_per_lead: null,
        pipeline: null,
        goal_attainment: null,
      }),
    });
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    for (const name of ['Spend vs budget', 'Cost per lead', 'Pipeline', 'Goal attainment']) {
      expect(within(screen.getByRole('group', { name })).getByText('–')).toBeInTheDocument();
    }
    expect(screen.queryByText('$0')).toBeNull();
    expect(screen.getByText('No planned budget')).toBeInTheDocument();
  });

  it('shows the server caveat about influenced numbers', async () => {
    serve([row('MC-1')], { caveat: 'Custom caveat from the server.' });
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByText('Custom caveat from the server.')).toBeInTheDocument();
  });
});

describe('campaign table', () => {
  it('has the mockup columns', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    const table = await screen.findByRole('table', { name: 'Portfolio campaigns' });
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual([
      'Campaign',
      'Status',
      'Spend',
      'Leads',
      'Cost per lead',
      'Pipeline',
      'Goal attainment',
      'Verdict',
    ]);
  });

  it('shows a row with key, name, status and figures', async () => {
    serve([row('MC-1', { verdict: 'scale' })]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    const line = await screen.findByRole('row', { name: 'MC-1 Campaign MC-1' });
    const cells = within(line);
    expect(cells.getByText('Live')).toBeInTheDocument();
    expect(cells.getByText('$1,200')).toBeInTheDocument();
    expect(cells.getByText('120')).toBeInTheDocument();
    expect(cells.getByText('$10')).toBeInTheDocument();
    expect(cells.getByText('$50,000')).toBeInTheDocument();
    expect(cells.getByText('82%')).toBeInTheDocument();
    expect(cells.getByRole('meter')).toHaveAttribute('aria-valuenow', '82');
    expect(cells.getByText('Scale')).toBeInTheDocument();
  });

  it.each([0.82, 0.95, 1.21])(
    'draws goal attainment %s as a plain accent bar, never a warning or error colour',
    async (ratio) => {
      serve([row('MC-1', { figures: figures({ goal_attainment: ratio }) })]);
      renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
      const line = await screen.findByRole('row', { name: 'MC-1 Campaign MC-1' });
      const meter = within(line).getByRole('meter');
      const shown = String(Math.min(100, Math.round(ratio * 100)));
      expect(meter).toHaveAttribute('aria-valuenow', shown);
      expect(meter).not.toHaveAttribute('data-level');
      const fill = meter.querySelector('i');
      expect(fill?.className).toContain('bg-s1');
      expect(fill?.className).not.toMatch(/bg-(warn|bad)/);
    },
  );

  it('shows dashes for a row without spend, leads, pipeline, attainment or verdict', async () => {
    serve([
      row('MC-2', {
        figures: figures({
          spend: null,
          leads: 0,
          cost_per_lead: null,
          pipeline: null,
          goal_attainment: null,
        }),
      }),
    ]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    const line = await screen.findByRole('row', { name: 'MC-2 Campaign MC-2' });
    expect(within(line).getAllByText('–')).toHaveLength(6);
    expect(within(line).queryByText(/\$0/)).toBeNull();
    expect(within(line).queryByRole('meter')).toBeNull();
  });

  it('opens the campaign by click and by Enter on the row', async () => {
    const onOpen = vi.fn();
    serve([row('MC-1')]);
    const user = userEvent.setup();
    renderWithQuery(<PortfolioView search={search()} onOpen={onOpen} />);
    const line = await screen.findByRole('row', { name: 'MC-1 Campaign MC-1' });
    await user.click(line);
    line.focus();
    await user.keyboard('{Enter}');
    expect(onOpen.mock.calls).toEqual([['MC-1'], ['MC-1']]);
  });

  it('says so when no campaign was active in the range', async () => {
    serve([], { totals: figures({ campaigns: 0, live: 0, leads: 0 }), by_type: [] });
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByText('No campaigns active in this date range.')).toBeInTheDocument();
  });
});

describe('by type', () => {
  it('has a row per type with its campaign count and figures', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    const table = await screen.findByRole('table', { name: 'By type' });
    const paid = within(within(table).getByRole('row', { name: /Paid ads/ }));
    expect(paid.getByText('2')).toBeInTheDocument();
    expect(paid.getByText('200')).toBeInTheDocument();
    const webinar = within(within(table).getByRole('row', { name: /Webinar/ }));
    expect(webinar.getByText('–', { selector: 'td:nth-child(2)' })).toBeInTheDocument();
  });

  it('draws the leads by type as bars scaled to the largest', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    const bars = within(screen.getByRole('list', { name: 'Leads by type' }));
    const items = bars.getAllByRole('listitem');
    expect(items.map((i) => i.textContent)).toEqual(['Paid ads200', 'Webinar50']);
    expect(items[0]?.querySelector('[data-fill]')).toHaveAttribute('data-fill', '100');
    expect(items[1]?.querySelector('[data-fill]')).toHaveAttribute('data-fill', '25');
  });
});

describe('states', () => {
  it('says it is loading', () => {
    serve([]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    expect(screen.getByRole('status')).toHaveTextContent('Loading the portfolio…');
  });

  it('shows an error with a retry that reads again', async () => {
    respondWith(() => ({ status: 500, body: { title: 'Server error', status: 500 } }));
    const user = userEvent.setup();
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load the portfolio.');
    serve([row('MC-1')]);
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('Campaign MC-1')).toBeInTheDocument();
  });

  it('has no serious accessibility violations', async () => {
    serve([row('MC-1', { verdict: 'stop' })]);
    const { container } = renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    await screen.findByText('Campaign MC-1');
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('the ad spend band', () => {
  it('with no ad accounts asks for the accounts only and shows the one calm line', async () => {
    serve([row('MC-1')]);
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    const band = within(await screen.findByRole('region', { name: 'Ad spend' }));
    expect(band.getByText('No ad connector is connected.')).toBeInTheDocument();
    expect(band.getByRole('link', { name: 'Ad import' })).toHaveAttribute(
      'href',
      '/campaigns?view=import',
    );
    expect(requested()).toEqual([`GET ${ACCOUNTS}`, `GET ${PATH}`].sort());
  });

  it('never breaks the Portfolio: a failed accounts read shows one calm line and the rows stay', async () => {
    respondWith((request) =>
      request.path === ACCOUNTS
        ? { status: 500, body: { code: 'internal', title: 'Internal error', status: 500 } }
        : { body: portfolio([row('MC-1')]) },
    );
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    const band = within(await screen.findByRole('region', { name: 'Ad spend' }));
    expect(band.getByText('Could not load the ad spend.')).toBeInTheDocument();
    expect(screen.getAllByText('MC-1').length).toBeGreaterThan(0);
  });

  it('never breaks the Portfolio: an accounts answer of another shape reads as an error', async () => {
    respondWith((request) =>
      request.path === ACCOUNTS ? { body: {} } : { body: portfolio([row('MC-1')]) },
    );
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    expect(await screen.findByText('Could not load the ad spend.')).toBeInTheDocument();
    expect(screen.getAllByText('MC-1').length).toBeGreaterThan(0);
  });

  it('with accounts and nothing unattributed says so, after one read of each', async () => {
    serve([row('MC-1')], {}, { accounts: [adAccount()] });
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    expect(
      await screen.findByText(
        'Nothing is unattributed: every imported ad campaign is mapped or ignored.',
      ),
    ).toBeInTheDocument();
    expect(requested()).toEqual(
      [`GET ${ACCOUNTS}`, `GET ${PATH}`, `GET ${UNATTRIBUTED}`, `GET ${CONNECTORS}`].sort(),
    );
  });

  it('shows a tile per platform and the latest month, the info line and the queue link', async () => {
    serve(
      [row('MC-1')],
      {},
      {
        accounts: [adAccount(), adAccount({ id: 'acc-2', platform: 'google' })],
        connectors: [
          {
            provider: 'google_ads',
            name: 'Google Ads',
            platform: 'google',
            installed: true,
            connected: true,
          },
        ],
        unattributed: [
          unattributed({ platform: 'google', month: '2026-10', amount: usd(233000), objects: 1 }),
          unattributed({ platform: 'google', month: '2026-09', amount: usd(9900), objects: 2 }),
          unattributed(),
        ],
      },
    );
    renderWithQuery(<PortfolioView search={search()} onOpen={vi.fn()} />);
    const band = within(await screen.findByRole('region', { name: 'Unattributed ad spend' }));
    const google = within(await band.findByRole('group', { name: 'Google Ads, October' }));
    expect(google.getByText('$2,330')).toBeInTheDocument();
    expect(google.getByText('1 unmapped object')).toBeInTheDocument();
    const meta = within(band.getByRole('group', { name: 'meta, October' }));
    expect(meta.getByText('$1,030')).toBeInTheDocument();
    expect(meta.getByText('3 unmapped objects')).toBeInTheDocument();
    expect(band.queryByRole('group', { name: 'Google Ads, September' })).toBeNull();
    expect(band.getByText(/never enters a campaign.s cost per stage/)).toBeInTheDocument();
    await userEvent.setup().click(band.getByRole('link', { name: 'Open the mapping queue' }));
    expect(lastSearch()).toEqual({ view: 'import' });
  });
});
