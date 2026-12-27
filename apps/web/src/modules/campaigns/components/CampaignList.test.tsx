import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CampaignsSearch } from '../search-params';
import type { Campaign } from '../types';
import {
  runAxe,
  TEMPLATES,
  installServer,
  lastSearch,
  makeCampaign,
  navigate,
  page,
  renderWithQuery,
  requestsTo,
  respondWith,
  seen,
  shortcuts,
} from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { CampaignList } = await import('./CampaignList');

installServer();
afterEach(cleanup);

const search = (over: Partial<CampaignsSearch> = {}): CampaignsSearch => ({ ...over });
const LIST = '/api/v1/campaigns';

/** The grouped answer of `POST /campaigns:query`. */
const grouped = (groups: [string, Campaign[]][]) => ({
  groups: groups.map(([key, items]) => ({ key, count: items.length, items, next_cursor: null })),
});

describe('List view requests (plan R4, R6)', () => {
  it('asks for the first page with a limit and the total, and no q without a filter', async () => {
    respondWith(() => ({ body: page([makeCampaign('MC-1')], null, 1) }));
    renderWithQuery(<CampaignList search={search()} />);
    await screen.findByRole('table', { name: 'Campaigns' });
    const [request] = requestsTo('GET', LIST);
    expect(request?.params.get('limit')).toBe('50');
    expect(request?.params.get('include_total')).toBe('true');
    expect(request?.params.has('q')).toBe(false);
    expect(request?.params.has('cursor')).toBe(false);
  });

  it('maps status, type, owner, channel, text, sort and group to the request', async () => {
    respondWith(() => ({ body: page([makeCampaign('MC-1')]) }));
    renderWithQuery(
      <CampaignList
        search={search({
          status: 'live,paused',
          type: 'webinar',
          owner: 'u-marcus',
          channel: 'LinkedIn',
          q: 'pilot',
          sort: '-name',
        })}
      />,
    );
    await screen.findByRole('table', { name: 'Campaigns' });
    const [request] = requestsTo('GET', LIST);
    expect(request?.params.get('q')).toBe(
      'status:live,paused type:webinar owner:u-marcus channels:LinkedIn pilot',
    );
    expect(request?.params.get('sort')).toBe('-name');
    expect(request?.params.has('group')).toBe(false);
  });

  it('groups through POST /campaigns:query and never puts group on the GET', async () => {
    respondWith(() => ({ body: grouped([['live', [makeCampaign('MC-1')]]]) }));
    renderWithQuery(
      <CampaignList
        search={search({ status: 'live', owner: 'u-marcus', sort: '-updated_at', group: 'type' })}
      />,
    );
    await screen.findByRole('table', { name: 'Campaigns' });
    expect(requestsTo('GET', LIST)).toEqual([]);
    expect(requestsTo('POST', `${LIST}:query`)[0]?.body).toEqual({
      filter: {
        and: [
          { field: 'status', op: 'in', value: ['live'] },
          { field: 'owner', op: 'eq', value: 'u-marcus' },
        ],
      },
      sort: [{ field: 'updated_at', dir: 'desc' }],
      group_by: { field: 'type', per_group_limit: 200 },
    });
  });

  it('offers only the sort fields the backend registers', () => {
    respondWith(() => ({ body: page([]) }));
    renderWithQuery(<CampaignList search={search()} />);
    const values = within(screen.getByLabelText('Sort'))
      .getAllByRole('option')
      .map((o) => o.getAttribute('value'));
    expect(values).toEqual(['', 'name', '-name', 'start', '-start', 'updated_at', '-updated_at']);
  });

  it('turns each control into a search update that keeps the other keys', async () => {
    respondWith(() => ({ body: page([makeCampaign('MC-1')]) }));
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search({ view: 'board' })} />);
    await user.selectOptions(screen.getByLabelText('Status'), 'live');
    expect(lastSearch({ view: 'board' })).toEqual({ view: 'board', status: 'live' });
    await user.selectOptions(screen.getByLabelText('Type'), 'webinar');
    expect(lastSearch()).toEqual({ type: 'webinar' });
    await user.selectOptions(screen.getByLabelText('Owner'), 'u-marcus');
    expect(lastSearch()).toEqual({ owner: 'u-marcus' });
    await user.selectOptions(screen.getByLabelText('Sort'), '-start');
    expect(lastSearch()).toEqual({ sort: '-start' });
    await user.selectOptions(screen.getByLabelText('Group by'), 'status');
    expect(lastSearch()).toEqual({ group: 'status' });
    // "all" clears the key.
    await user.selectOptions(screen.getByLabelText('Status'), 'all');
    expect(lastSearch({ status: 'live' })).toEqual({});
  });

  it('lists the owners by name', () => {
    respondWith(() => ({ body: page([]) }));
    renderWithQuery(<CampaignList search={search()} />);
    const owner = screen.getByLabelText('Owner');
    expect(within(owner).getByRole('option', { name: 'Marcus Chen' })).toHaveValue('u-marcus');
    expect(owner.textContent).not.toContain('u-marcus');
  });

  it('commits the channel and the text filter after a pause', async () => {
    respondWith(() => ({ body: page([]) }));
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search()} />);
    await user.type(screen.getByLabelText('Channel'), 'Zoom');
    await waitFor(() => {
      expect(lastSearch()).toEqual({ channel: 'Zoom' });
    });
    await user.type(screen.getByLabelText('Search campaigns'), 'pilot');
    await waitFor(() => {
      expect(lastSearch()).toEqual({ q: 'pilot' });
    });
  });
});

describe('List view paging (plan R4)', () => {
  const pages = (request: { params: URLSearchParams }) =>
    request.params.get('cursor') === 'c2'
      ? { body: page([makeCampaign('MC-3', { name: 'Third' })], null, 3) }
      : request.params.get('q') === 'status:live'
        ? { body: page([makeCampaign('MC-9', { name: 'Only live' })], null, 1) }
        : {
            body: page(
              [makeCampaign('MC-1', { name: 'First' }), makeCampaign('MC-2', { name: 'Second' })],
              'c2',
              3,
            ),
          };

  it('loads the next page with the cursor and hides the button at the end', async () => {
    respondWith(pages);
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search()} />);
    await screen.findByText('First');
    expect(screen.queryByText('Third')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    await screen.findByText('Third');
    expect(requestsTo('GET', LIST).at(-1)?.params.get('cursor')).toBe('c2');
    expect(screen.getByText('First')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
  });

  it('starts again from the first page when a filter changes', async () => {
    respondWith(pages);
    const user = userEvent.setup();
    const view = renderWithQuery(<CampaignList search={search()} />);
    await screen.findByText('First');
    await user.click(screen.getByRole('button', { name: 'Load more' }));
    await screen.findByText('Third');
    seen.length = 0;
    view.rerender(<CampaignList search={search({ status: 'live' })} />);
    await screen.findByText('Only live');
    expect(screen.queryByText('First')).toBeNull();
    expect(screen.queryByText('Third')).toBeNull();
    const requests = requestsTo('GET', LIST);
    expect(requests.every((r) => !r.params.has('cursor'))).toBe(true);
    expect(requests[0]?.params.get('q')).toBe('status:live');
  });
});

describe('List view rows', () => {
  it('shows key, name, type, status, owner by name, dates, goal and spend of budget', async () => {
    respondWith(() => ({
      body: page(
        [
          makeCampaign('MC-2', {
            name: 'LinkedIn ads: pilot program',
            goal: {
              version: 1,
              metric_key: 'MET-7',
              metric_name: 'Pilot requests',
              metric_version: null,
              model: 'first',
              lookback_days: 30,
              curve: null,
              target: 40,
              direction: 'up',
              due_date: '2026-11-20',
              window_days: 30,
              secondary: [],
              guardrails: [],
              set_by: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
              reason: null,
              set_at: '2026-10-01T09:00:00Z',
            },
            spend_total: { amount_minor: 278000, currency: 'USD' },
            budget_planned: { amount_minor: 400000, currency: 'USD' },
          }),
        ],
        null,
        1,
      ),
    }));
    renderWithQuery(<CampaignList search={search()} />);
    const row = (await screen.findByText('LinkedIn ads: pilot program')).closest('tr');
    expect(row).not.toBeNull();
    const cells = within(row as HTMLElement);
    expect(cells.getByText('MC-2')).toBeInTheDocument();
    expect(cells.getByText('Paid ads')).toBeInTheDocument();
    expect(cells.getByText('Live')).toBeInTheDocument();
    expect(cells.getByText('Sofia Reyes')).toBeInTheDocument();
    expect(cells.getByText('Oct 6 → Nov 20')).toBeInTheDocument();
    // Goal: the metric and target, with a muted label and no meter or progress number.
    expect(cells.getByText('Not measured yet')).toBeInTheDocument();
    expect(cells.getByText('Pilot requests: 40')).toBeInTheDocument();
    expect(cells.queryByRole('meter')).toBeNull();
    expect(cells.queryByRole('progressbar')).toBeNull();
    expect(row).toHaveTextContent('$2,780 of $4,000');
    expect(row?.textContent).not.toContain('u-sofia');
  });

  it('shows a dash for no spend, never a zero, and says so for no goal', async () => {
    respondWith(() => ({
      body: page([makeCampaign('MC-4', { name: 'Quiet', spend_total: null })]),
    }));
    renderWithQuery(<CampaignList search={search()} />);
    const row = (await screen.findByText('Quiet')).closest('tr') as HTMLElement;
    expect(row).toHaveTextContent('– of $2,500');
    expect(row.textContent).not.toContain('$0');
    expect(within(row).getByText('No goal set')).toBeInTheDocument();
    expect(within(row).queryByText('Not measured yet')).toBeNull();
  });

  it('shows a euro company spend with its own currency, and a null spend as a dash', async () => {
    respondWith(() => ({
      body: page([
        makeCampaign('MC-5', {
          name: 'Euro run',
          spend_total: { amount_minor: 120000, currency: 'EUR' },
          budget_planned: { amount_minor: 400000, currency: 'EUR' },
        }),
        makeCampaign('MC-6', { name: 'Not started', spend_total: null }),
      ]),
    }));
    renderWithQuery(<CampaignList search={search()} />);
    const euro = (await screen.findByText('Euro run')).closest('tr') as HTMLElement;
    expect(euro).toHaveTextContent('€1,200 of €4,000');
    const none = screen.getByText('Not started').closest('tr') as HTMLElement;
    expect(none).toHaveTextContent('– of $2,500');
    expect(none.textContent).not.toContain('0 of');
  });

  it('opens the campaign page on click and on Enter from a focused row', async () => {
    respondWith(() => ({ body: page([makeCampaign('MC-1', { name: 'First' })]) }));
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search()} />);
    const row = (await screen.findByText('First')).closest('tr') as HTMLElement;
    await user.click(row);
    expect(navigate).toHaveBeenLastCalledWith({ to: '/campaigns/$key', params: { key: 'MC-1' } });
    navigate.mockClear();
    row.focus();
    expect(row).toHaveAttribute('tabindex', '0');
    await user.keyboard('{Enter}');
    expect(navigate).toHaveBeenCalledWith({ to: '/campaigns/$key', params: { key: 'MC-1' } });
  });

  it('groups under headings with counts', async () => {
    respondWith(() => ({
      body: grouped([
        [
          'live',
          [makeCampaign('MC-1', { status: 'live' }), makeCampaign('MC-2', { status: 'live' })],
        ],
        ['paused', [makeCampaign('MC-3', { status: 'paused' })]],
      ]),
    }));
    const { container } = renderWithQuery(<CampaignList search={search({ group: 'status' })} />);
    await screen.findByRole('table', { name: 'Campaigns' });
    const headings = [...container.querySelectorAll('[data-group-heading]')];
    expect(headings.map((h) => h.textContent.replace(/\s+/g, ' ').trim())).toEqual([
      'Live 2',
      'Paused 1',
    ]);
  });

  it('has no group headings without a group', async () => {
    respondWith(() => ({ body: page([makeCampaign('MC-1')]) }));
    const { container } = renderWithQuery(<CampaignList search={search()} />);
    await screen.findByRole('table', { name: 'Campaigns' });
    expect(container.querySelector('[data-group-heading]')).toBeNull();
  });
});

describe('List view states (ADR-0022)', () => {
  it('says "No campaigns match these filters." for an empty page', async () => {
    respondWith(() => ({ body: page([], null, 0) }));
    renderWithQuery(<CampaignList search={search({ status: 'closed' })} />);
    expect(await screen.findByText('No campaigns match these filters.')).toBeInTheDocument();
  });

  it('shows a loading line first', () => {
    respondWith(() => ({ body: page([]) }));
    renderWithQuery(<CampaignList search={search()} />);
    expect(screen.getByRole('status')).toHaveTextContent('Loading campaigns');
  });

  it('shows an error with a retry that asks again', async () => {
    let fail = true;
    respondWith(() =>
      fail
        ? { status: 500, body: { code: 'internal', title: 'Boom', status: 500 } }
        : { body: page([makeCampaign('MC-1', { name: 'Back' })]) },
    );
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search()} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('Could not load campaigns');
    fail = false;
    await user.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('Back')).toBeInTheDocument();
  });

  it('writes the sub line from what is loaded: count, live and spend', async () => {
    respondWith(() => ({
      body: page(
        [
          makeCampaign('MC-1', { spend_total: { amount_minor: 100000, currency: 'USD' } }),
          makeCampaign('MC-2', {
            status: 'draft',
            spend_total: { amount_minor: 50000, currency: 'USD' },
          }),
        ],
        null,
        2,
      ),
    }));
    renderWithQuery(<CampaignList search={search()} />);
    expect(await screen.findByText('2 campaigns · 1 live · $1,500 spent')).toBeInTheDocument();
  });
});

describe('view tabs (plan R3)', () => {
  it('shows the four tabs with the current view marked', () => {
    respondWith(() => ({ body: page([]) }));
    renderWithQuery(<CampaignList search={search({ view: 'board' })} />);
    const tabs = within(screen.getByRole('navigation', { name: 'Campaign views' }));
    expect(tabs.getAllByRole('button').map((b) => b.textContent)).toEqual([
      'List',
      'Board',
      'Calendar',
      'Portfolio',
    ]);
    expect(tabs.getByRole('button', { name: 'Board' })).toHaveAttribute('aria-current', 'page');
    expect(tabs.getByRole('button', { name: 'List' })).not.toHaveAttribute('aria-current');
  });

  it('writes the view to the URL, and List clears it', async () => {
    respondWith(() => ({ body: page([]) }));
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search({ view: 'board' })} />);
    await user.click(screen.getByRole('button', { name: 'Portfolio' }));
    expect(lastSearch({ view: 'board' })).toEqual({ view: 'portfolio' });
    await user.click(screen.getByRole('button', { name: 'List' }));
    expect(lastSearch({ view: 'board' })).toEqual({});
  });

  it('the calendar view reads the calendar endpoint, not the list', async () => {
    respondWith(() => ({
      body: {
        from: '2026-10-01',
        to: '2026-12-31',
        today: '2026-11-02',
        items: [
          {
            key: 'MC-1',
            name: 'Pilot',
            type: 'paid_ads',
            status: 'live',
            owner: { id: 'u-sofia', name: 'Sofia Reyes', handle: '@sreyes' },
            start: '2026-10-06',
            end: '2026-11-20',
            markers: [],
            pins: [],
          },
        ],
        undated: 0,
      },
    }));
    renderWithQuery(
      <CampaignList
        search={search({
          view: 'calendar',
          from: '2026-10-01',
          to: '2026-12-31',
          type: 'paid_ads',
        })}
      />,
    );
    expect(await screen.findByRole('button', { name: 'MC-1 Pilot' })).toBeInTheDocument();
    expect(requestsTo('GET', LIST)).toEqual([]);
    const [request] = requestsTo('GET', `${LIST}/calendar`);
    expect(request?.params.get('from')).toBe('2026-10-01');
    expect(request?.params.getAll('type')).toEqual(['paid_ads']);
  });

  it('the portfolio view reads the portfolio endpoint, not the list', async () => {
    const zero = {
      campaigns: 0,
      live: 0,
      spend: null,
      budget_planned: null,
      leads: 0,
      cost_per_lead: null,
      pipeline: null,
      won: 0,
      goal_attainment: null,
    };
    respondWith(() => ({
      body: {
        from: null,
        to: null,
        currency: 'USD',
        totals: zero,
        by_type: [],
        rows: [],
        caveat: 'Influenced numbers are not additive across campaigns.',
      },
    }));
    renderWithQuery(<CampaignList search={search({ view: 'portfolio', status: 'live' })} />);
    expect(await screen.findByText('No campaigns active in this date range.')).toBeInTheDocument();
    expect(requestsTo('GET', LIST)).toEqual([]);
    expect(requestsTo('GET', `${LIST}/portfolio`)[0]?.params.getAll('status')).toEqual(['live']);
  });

  it.each(['calendar', 'portfolio'] as const)(
    'the %s keeps the status, type and owner filters and drops channel, text, sort and group',
    (view) => {
      respondWith(() => ({ status: 500, body: { title: 'Server error', status: 500 } }));
      renderWithQuery(<CampaignList search={search({ view })} />);
      expect(screen.getByLabelText('Status')).toBeInTheDocument();
      expect(screen.getByLabelText('Type')).toBeInTheDocument();
      expect(screen.getByLabelText('Owner')).toBeInTheDocument();
      expect(screen.queryByLabelText('Sort')).toBeNull();
      expect(screen.queryByLabelText('Group by')).toBeNull();
    },
  );

  it('an unknown view value falls back to the list', async () => {
    respondWith(() => ({ body: page([makeCampaign('MC-1')]) }));
    renderWithQuery(<CampaignList search={search({ view: undefined })} />);
    expect(await screen.findByRole('table', { name: 'Campaigns' })).toBeInTheDocument();
  });
});

describe('New campaign entry points', () => {
  it('the primary button sets ?new=1', async () => {
    respondWith(() => ({ body: page([]) }));
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search()} />);
    await user.click(screen.getByRole('button', { name: 'New campaign' }));
    expect(lastSearch()).toEqual({ new: 1 });
  });

  it('the c key on the list sets ?new=1', () => {
    respondWith(() => ({ body: page([]) }));
    renderWithQuery(<CampaignList search={search()} />);
    const binding = shortcuts.get('campaigns.new');
    expect(binding).toBeDefined();
    binding?.run();
    expect(lastSearch()).toEqual({ new: 1 });
  });

  it('?new=1 opens the dialog, and closing it clears the key', async () => {
    respondWith((request) =>
      request.path.endsWith('/templates') ? { body: TEMPLATES } : { body: page([]) },
    );
    const user = userEvent.setup();
    renderWithQuery(<CampaignList search={search({ new: 1 })} />);
    const dialog = await screen.findByRole('dialog', { name: 'New campaign' });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(lastSearch({ new: 1 })).toEqual({});
  });
});

describe('List view accessibility', () => {
  it('has no serious axe violations with rows and with an empty page', async () => {
    respondWith(() => ({
      body: grouped([['paid_ads', [makeCampaign('MC-1'), makeCampaign('MC-2')]]]),
    }));
    const view = renderWithQuery(<CampaignList search={search({ group: 'type' })} />);
    await screen.findByRole('table', { name: 'Campaigns' });
    expect(await runAxe(document.body)).toEqual([]);
    view.unmount();
    respondWith(() => ({ body: page([], null, 0) }));
    renderWithQuery(<CampaignList search={search()} />);
    await screen.findByText('No campaigns match these filters.');
    expect(await runAxe(document.body)).toEqual([]);
  });
});

describe('Ad import view (CM6d)', () => {
  it('shows the Ad import screen at ?view=import and never reads the campaign list', async () => {
    respondWith(() => ({ body: { items: [] } }));
    renderWithQuery(<CampaignList search={search({ view: 'import' })} />);
    expect(await screen.findByRole('heading', { name: 'Ad import' })).toBeInTheDocument();
    await screen.findByText('No ad connector is connected');
    expect(requestsTo('GET', LIST)).toHaveLength(0);
    expect(screen.queryByRole('table', { name: 'Campaigns' })).not.toBeInTheDocument();
  });

  it('makes no import request on the normal list', async () => {
    respondWith(() => ({ body: page([makeCampaign('MC-1')], null, 1) }));
    renderWithQuery(<CampaignList search={search()} />);
    await screen.findByRole('table', { name: 'Campaigns' });
    expect(seen.some((r) => r.path.includes('/import'))).toBe(false);
  });
});
