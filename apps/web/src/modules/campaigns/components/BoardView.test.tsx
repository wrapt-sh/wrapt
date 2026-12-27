import { cleanup, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import type { CampaignsSearch } from '../search-params';
import type { Campaign } from '../types';
import {
  runAxe,
  installServer,
  makeCampaign,
  navigate,
  notify,
  page,
  renderWithQuery,
  requestsTo,
  respondWith,
  seen,
  viewer,
  type Seen,
} from './test-kit';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('./test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

const { BoardView } = await import('./BoardView');

installServer();
afterEach(cleanup);

const search = (over: Partial<CampaignsSearch> = {}): CampaignsSearch => ({ ...over });
const LIST = '/api/v1/campaigns';

/** Answers each column's query from a data set: the q's `status:` list picks the rows. */
function serve(
  all: Campaign[],
  extra?: (request: Seen) => { status?: number; body?: unknown } | undefined,
) {
  respondWith((request) => {
    const custom = extra?.(request);
    if (custom) return custom;
    const statuses = /status:([a-z,]+)/.exec(request.params.get('q') ?? '')?.[1]?.split(',') ?? [];
    const rows = all.filter((c) => statuses.includes(c.status));
    return { body: page(rows, null, rows.length) };
  });
}

const column = (name: string) => screen.getByRole('region', { name });

describe('Board columns', () => {
  const all = [
    makeCampaign('MC-1', { name: 'Drafty', status: 'draft' }),
    makeCampaign('MC-2', { name: 'Planny', status: 'planned' }),
    makeCampaign('MC-3', { name: 'Runny', status: 'live' }),
    makeCampaign('MC-4', { name: 'Napping', status: 'paused' }),
    makeCampaign('MC-5', { name: 'Halted', status: 'stopped' }),
    makeCampaign('MC-6', { name: 'Finished', status: 'completed' }),
    makeCampaign('MC-7', { name: 'Reading', status: 'measuring' }),
    makeCampaign('MC-8', { name: 'Shelved', status: 'closed' }),
  ];

  it('shows the five columns in order', async () => {
    serve(all);
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByText('Drafty');
    expect(
      screen.getAllByRole('heading', { level: 2 }).map((h) => h.firstChild?.textContent),
    ).toEqual(['Draft and planned', 'Live', 'Paused', 'Measuring', 'Closed']);
  });

  it('puts every status in its column; stopped and completed show in Measuring', async () => {
    serve(all);
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByText('Drafty');
    await screen.findByText('Shelved');
    const names = (region: string) =>
      within(column(region))
        .getAllByRole('article')
        .map((a) => a.getAttribute('aria-label'));
    expect(names('Draft and planned')).toEqual(['Drafty', 'Planny']);
    expect(names('Live')).toEqual(['Runny']);
    expect(names('Paused')).toEqual(['Napping']);
    expect(names('Measuring')).toEqual(['Halted', 'Finished', 'Reading']);
    expect(names('Closed')).toEqual(['Shelved']);
  });

  it('sends one query per column with its own statuses', async () => {
    serve(all);
    renderWithQuery(<BoardView search={search({ type: 'event' })} />);
    await screen.findByText('Shelved');
    expect(
      requestsTo('GET', LIST)
        .map((r) => r.params.get('q'))
        .sort(),
    ).toEqual(
      [
        'status:draft,planned type:event',
        'status:live type:event',
        'status:paused type:event',
        'status:stopped,completed,measuring type:event',
        'status:closed type:event',
      ].sort(),
    );
  });

  it('narrows columns by a status filter and leaves the others empty without a request', async () => {
    serve(all);
    renderWithQuery(<BoardView search={search({ status: 'paused' })} />);
    await screen.findByText('Napping');
    expect(requestsTo('GET', LIST)).toHaveLength(1);
    expect(within(column('Live')).getByText('No campaigns')).toBeInTheDocument();
  });

  it('shows a card with key, status, owner, type and the budget line', async () => {
    serve([
      makeCampaign('MC-3', {
        name: 'Runny',
        status: 'live',
        spend_total: { amount_minor: 100000, currency: 'USD' },
        budget_planned: { amount_minor: 250000, currency: 'USD' },
      }),
    ]);
    renderWithQuery(<BoardView search={search()} />);
    const card = await screen.findByRole('article', { name: 'Runny' });
    const inside = within(card);
    expect(inside.getByText('MC-3')).toBeInTheDocument();
    expect(inside.getByText('Live')).toBeInTheDocument();
    expect(inside.getByText('Sofia Reyes')).toBeInTheDocument();
    expect(inside.getByText('Paid ads')).toBeInTheDocument();
    expect(card).toHaveTextContent('$1,000 of $2,500');
    expect(card.textContent).not.toContain('u-sofia');
  });

  it('shows a dash for no spend on a card', async () => {
    serve([makeCampaign('MC-3', { name: 'Runny', spend_total: null })]);
    renderWithQuery(<BoardView search={search()} />);
    const card = await screen.findByRole('article', { name: 'Runny' });
    expect(card).toHaveTextContent('– of $2,500');
  });

  it('shows a euro company spend with its own currency, and a null spend as a dash', async () => {
    serve([
      makeCampaign('MC-3', {
        name: 'Runny',
        spend_total: { amount_minor: 100000, currency: 'EUR' },
        budget_planned: { amount_minor: 250000, currency: 'EUR' },
      }),
      makeCampaign('MC-4', { name: 'Quiet', spend_total: null }),
    ]);
    renderWithQuery(<BoardView search={search()} />);
    expect(await screen.findByRole('article', { name: 'Runny' })).toHaveTextContent(
      '€1,000 of €2,500',
    );
    expect(screen.getByRole('article', { name: 'Quiet' })).toHaveTextContent('– of $2,500');
  });

  it('opens the page from the card name', async () => {
    serve(all);
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await user.click(await screen.findByRole('button', { name: 'Runny' }));
    expect(navigate).toHaveBeenCalledWith({ to: '/campaigns/$key', params: { key: 'MC-3' } });
  });
});

describe('Board paging per column (plan R4)', () => {
  it('shows the column total, not the loaded count, and loads more in that column only', async () => {
    respondWith((request) => {
      const q = request.params.get('q') ?? '';
      if (q === 'status:live') {
        return request.params.get('cursor') === 'l2'
          ? { body: page([makeCampaign('MC-12', { name: 'Live twelve' })], null, 12) }
          : { body: page([makeCampaign('MC-11', { name: 'Live eleven' })], 'l2', 12) };
      }
      return { body: page([], null, 0) };
    });
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByText('Live eleven');
    // Header total 12 with one card loaded.
    expect(within(column('Live')).getByRole('heading', { level: 2 })).toHaveTextContent('Live12');
    expect(within(column('Paused')).queryByRole('button', { name: /Load more/ })).toBeNull();
    seen.length = 0;
    await user.click(screen.getByRole('button', { name: 'Load more in Live' }));
    await screen.findByText('Live twelve');
    const requests = requestsTo('GET', LIST);
    expect(requests).toHaveLength(1);
    expect(requests[0]?.params.get('cursor')).toBe('l2');
    expect(requests[0]?.params.get('q')).toBe('status:live');
    expect(screen.queryByRole('button', { name: 'Load more in Live' })).toBeNull();
  });

  it('shows that a later page failed, keeps the cards, and retries it', async () => {
    let fail = true;
    respondWith((request) => {
      if (request.params.get('q') !== 'status:live') return { body: page([], null, 0) };
      if (request.params.get('cursor') === 'l2')
        return fail
          ? { status: 500, body: { code: 'internal', title: 'Boom', status: 500 } }
          : { body: page([makeCampaign('MC-12', { name: 'Live twelve' })], null, 2) };
      return { body: page([makeCampaign('MC-11', { name: 'Live eleven' })], 'l2', 2) };
    });
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByText('Live eleven');
    await user.click(screen.getByRole('button', { name: 'Load more in Live' }));
    const alert = await within(column('Live')).findByRole('alert');
    expect(alert).toHaveTextContent('Could not load more.');
    expect(screen.getByText('Live eleven')).toBeInTheDocument();
    fail = false;
    await user.click(within(alert).getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('Live twelve')).toBeInTheDocument();
    expect(within(column('Live')).queryByRole('alert')).toBeNull();
  });

  it('starts every column again when a filter changes', async () => {
    serve([makeCampaign('MC-3', { name: 'Runny', type: 'paid_ads' })]);
    const view = renderWithQuery(<BoardView search={search()} />);
    await screen.findByText('Runny');
    seen.length = 0;
    view.rerender(<BoardView search={search({ type: 'event' })} />);
    await waitFor(() => {
      expect(requestsTo('GET', LIST).length).toBeGreaterThanOrEqual(5);
    });
    expect(requestsTo('GET', LIST).every((r) => !r.params.has('cursor'))).toBe(true);
  });

  it('shows a column error with a retry, and the other columns stay', async () => {
    respondWith((request) =>
      request.params.get('q') === 'status:paused'
        ? { status: 500, body: { code: 'internal', title: 'Boom', status: 500 } }
        : { body: page([], null, 0) },
    );
    renderWithQuery(<BoardView search={search()} />);
    const alert = await within(column('Paused')).findByRole('alert');
    expect(alert).toHaveTextContent('Could not load this column.');
    expect(within(column('Live')).getByText('No campaigns')).toBeInTheDocument();
  });
});

describe('Board card actions', () => {
  const card = (over: Partial<Campaign>) =>
    makeCampaign('MC-3', {
      name: 'Runny',
      allowed_actions: ['launch', 'stop'],
      status: 'planned',
      ...over,
    });

  it('has a keyboard-reachable actions button that opens Open, Launch and Stop', async () => {
    serve([card({})]);
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByRole('article', { name: 'Runny' });
    await user.click(screen.getByRole('button', { name: 'Actions for Runny' }));
    expect(await screen.findByRole('menuitem', { name: 'Open' })).toBeInTheDocument();
    expect(screen.getByRole('menuitem', { name: 'Launch' })).toBeInTheDocument();
    expect(screen.getByRole('menuitem', { name: 'Stop' })).toBeInTheDocument();
  });

  it('launches by a direct mutation with the version', async () => {
    serve([card({ version: 4 })], (request) =>
      request.method === 'POST' ? { body: makeCampaign('MC-3', { status: 'live' }) } : undefined,
    );
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByRole('article', { name: 'Runny' });
    await user.click(screen.getByRole('button', { name: 'Actions for Runny' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Launch' }));
    await waitFor(() => {
      expect(requestsTo('POST', '/api/v1/campaigns/MC-3:launch')).toHaveLength(1);
    });
  });

  it('shows the guard line when a launch is refused', async () => {
    serve([card({})], (request) =>
      request.method === 'POST'
        ? {
            status: 409,
            body: {
              code: 'conflict',
              module_code: 'campaigns.guard_failed',
              title: 'Guard',
              status: 409,
              guard: 'goal',
            },
          }
        : undefined,
    );
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByRole('article', { name: 'Runny' });
    await user.click(screen.getByRole('button', { name: 'Actions for Runny' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Launch' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith({ title: 'Set a primary goal before launching.' });
    });
  });

  it('Stop routes to the page with the stop action', async () => {
    serve([card({})]);
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByRole('article', { name: 'Runny' });
    await user.click(screen.getByRole('button', { name: 'Actions for Runny' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Stop' }));
    expect(navigate).toHaveBeenCalledWith({
      to: '/campaigns/$key',
      params: { key: 'MC-3' },
      search: { action: 'stop' },
    });
  });

  it('offers only Open to a member who is not on the campaign (R5)', async () => {
    viewer.role = 'member';
    serve([card({ owner: { id: 'u-marcus', name: 'Marcus Chen', handle: '@mchen' } })]);
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByRole('article', { name: 'Runny' });
    await user.click(screen.getByRole('button', { name: 'Actions for Runny' }));
    expect(await screen.findByRole('menuitem', { name: 'Open' })).toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Launch' })).toBeNull();
    expect(screen.queryByRole('menuitem', { name: 'Stop' })).toBeNull();
  });

  it('shows a read-only line for a 403', async () => {
    serve([card({})], (request) =>
      request.method === 'POST'
        ? { status: 403, body: { code: 'forbidden', title: 'Forbidden', status: 403 } }
        : undefined,
    );
    const user = userEvent.setup();
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByRole('article', { name: 'Runny' });
    await user.click(screen.getByRole('button', { name: 'Actions for Runny' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Launch' }));
    await waitFor(() => {
      expect(notify).toHaveBeenCalledWith({
        title: 'You can view this campaign but not change it.',
      });
    });
  });
});

describe('Board accessibility', () => {
  it('has no serious axe violations', async () => {
    serve([
      makeCampaign('MC-1', { name: 'Drafty', status: 'draft' }),
      makeCampaign('MC-3', { name: 'Runny', status: 'live', allowed_actions: ['pause', 'stop'] }),
      makeCampaign('MC-8', { name: 'Shelved', status: 'closed' }),
    ]);
    renderWithQuery(<BoardView search={search()} />);
    await screen.findByText('Runny');
    expect(await runAxe(document.body)).toEqual([]);
  });
});
