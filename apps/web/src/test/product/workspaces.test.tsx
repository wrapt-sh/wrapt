import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { problem } from '@/mocks/http';
import { runAxe } from '../axe';
import { open, server, setupProductWorld } from './harness';

setupProductWorld();

afterEach(() => {
  server.events.removeAllListeners();
});

const LIST = '/api/v1/product/workspaces';
const table = async () => within(await screen.findByRole('region', { name: 'Workspaces' }));
const rows = async () => (await table()).getAllByRole('row').slice(1);
const cells = (row: HTMLElement) =>
  within(row)
    .getAllByRole('cell')
    .map((c) => c.textContent);
const headers = async () => (await table()).getAllByRole('columnheader').map((h) => h.textContent);

/** The list requests the screen makes from now on. */
function lists(): URLSearchParams[] {
  const seen: URLSearchParams[] = [];
  server.events.on('request:start', ({ request }) => {
    const url = new URL(request.url);
    if (url.pathname === LIST && request.method === 'GET') seen.push(url.searchParams);
  });
  return seen;
}

describe('Product analytics Workspaces tab (DT6b I5, PA-FR-37)', () => {
  it('lists the workspaces with company chip, stage, active users and the account metrics', async () => {
    await open('/product/workspaces');
    await (await table()).findByRole('button', { name: 'northwind' });
    expect(await headers()).toEqual([
      'Workspace',
      'Company',
      'Stage',
      'Weekly active users',
      'Imports, 7d',
      'Quality Check runs, 7d',
      'MRR',
      'Plan',
    ]);
    const found = await rows();
    expect(found).toHaveLength(6);
    // Most active first; the company is a chip by name, the stage by the CRM's label.
    expect(cells(found[0] as HTMLElement).slice(2)).toEqual([
      'Won',
      '96',
      '388',
      '77',
      '$12,000',
      'Business',
    ]);
    expect(
      within(found[0] as HTMLElement).getByRole('button', { name: 'pinecrest' }),
    ).toBeVisible();
    expect(
      within(found[0] as HTMLElement).getByRole('link', { name: /Pinecrest Games/ }),
    ).toBeVisible();
  });

  it('shows no MRR and plan columns without dc:revenue', async () => {
    await open('/product/workspaces', { user: 1 });
    await (await table()).findByRole('button', { name: 'northwind' });
    expect(await headers()).toEqual([
      'Workspace',
      'Company',
      'Stage',
      'Weekly active users',
      'Imports, 7d',
      'Quality Check runs, 7d',
    ]);
  });

  it('searches by text through the URL and the request', async () => {
    const user = userEvent.setup();
    const seen = lists();
    const { router } = await open('/product/workspaces');
    await (await table()).findByRole('button', { name: 'northwind' });
    await user.type(screen.getByRole('searchbox', { name: 'Search workspaces' }), 'trial');
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ q: 'trial' });
    });
    await waitFor(async () => {
      expect(await rows()).toHaveLength(2);
    });
    expect(seen.some((p) => p.get('q') === 'trial')).toBe(true);
  });

  it('pages with next_cursor', async () => {
    const user = userEvent.setup();
    const seen = lists();
    server.use(
      http.get(LIST, ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        const w = (name: string) => ({
          namespace: 'acme',
          account_id: name,
          name,
          created_at: '2026-08-01T00:00:00Z',
          weekly_active_users: 3,
          metrics: [],
          company: null,
          revenue: null,
        });
        return HttpResponse.json({
          items: cursor ? [w('second-page')] : [w('first-page')],
          columns: [],
          revenue: false,
          total: 2,
          next_cursor: cursor ? null : 'o:1',
        });
      }),
    );
    await open('/product/workspaces');
    await (await table()).findByRole('button', { name: 'first-page' });
    await user.click(screen.getByRole('button', { name: 'Show more workspaces' }));
    await (await table()).findByRole('button', { name: 'second-page' });
    expect(screen.queryByRole('button', { name: 'Show more workspaces' })).toBeNull();
    expect(seen.map((p) => p.get('cursor'))).toEqual([null, 'o:1']);
  });

  it('shows an alert when the list cannot be read', async () => {
    server.use(http.get(LIST, () => problem(500, 'internal', 'Boom')));
    await open('/product/workspaces');
    expect(await screen.findByText('The workspaces could not be loaded.')).toBeVisible();
  });

  it('has no serious accessibility violations', async () => {
    const { container } = await open('/product/workspaces');
    await (await table()).findByRole('button', { name: 'northwind' });
    await screen.findByRole('list', { name: 'Events' });
    expect(await runAxe(container)).toEqual([]);
  });
});

describe('Workspaces account drawer (DT6b I5, PA-FR-38)', { timeout: 20_000 }, () => {
  const drawer = async (name: string) => within(await screen.findByRole('dialog', { name }));

  it('opens from a row with the tiles, the 28-day chart and the company', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product/workspaces');
    await user.click(await (await table()).findByRole('button', { name: 'pinecrest' }));
    const d = await drawer('pinecrest');
    expect(router.state.location.search).toMatchObject({ account: 'acme/pinecrest' });
    expect(await d.findByRole('group', { name: 'Weekly active users' })).toHaveTextContent('96');
    expect(d.getByRole('group', { name: 'Imports, 7d' })).toHaveTextContent('388');
    expect(d.getByRole('group', { name: 'MRR' })).toHaveTextContent('$12,000');
    expect(d.getByRole('group', { name: 'Plan' })).toHaveTextContent('Business');
    expect(await d.findByRole('link', { name: /Pinecrest Games/ })).toBeVisible();
    expect(d.getByRole('region', { name: 'Active users, last 28 days' })).toBeVisible();
    // Reading its own events needs the namespace of the account.
    expect(await d.findByText('quality_check_passed')).toBeVisible();
  });

  it('leaves MRR and plan out without dc:revenue', async () => {
    await open('/product/workspaces?account=acme/pinecrest', { user: 1 });
    const d = await drawer('pinecrest');
    await d.findByRole('group', { name: 'Weekly active users' });
    expect(d.queryByRole('group', { name: 'MRR' })).toBeNull();
    expect(d.queryByRole('group', { name: 'Plan' })).toBeNull();
  });

  it('closes by clearing the account from the URL', async () => {
    const user = userEvent.setup();
    const { router } = await open('/product/workspaces?account=acme/pinecrest');
    await drawer('pinecrest');
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(router.state.location.search).not.toHaveProperty('account');
    });
  });

  it('says so when the workspace is not found', async () => {
    await open('/product/workspaces?account=acme/nobody');
    expect(
      await screen.findByText('This workspace was not found or you cannot see it.'),
    ).toBeVisible();
  });

  it('opens the timeline of a user from an event with dc:analytics.pii (PA-FR-51)', async () => {
    const user = userEvent.setup();
    const bodies: { filters?: { field: string; value: string }[] }[] = [];
    server.events.on('request:start', ({ request }) => {
      if (request.method !== 'POST' || !request.url.endsWith('/analytics:query')) return;
      void request
        .clone()
        .json()
        .then((b: { filters?: { field: string; value: string }[] }) => bodies.push(b));
    });
    const { router } = await open('/product/workspaces?account=acme/northwind');
    const d = await drawer('northwind');
    const links = await d.findAllByRole('button', { name: 'Timeline' });
    await user.click(links[0] as HTMLElement);
    const t = await drawer('User timeline');
    expect(router.state.location.search).toMatchObject({ user: 'u_1000' });
    expect(await t.findByText('quality_check_failed')).toBeVisible();
    // Only the events of that user were asked for.
    expect(
      bodies.some((b) => b.filters?.some((f) => f.field === 'user_id' && f.value === 'u_1000')),
    ).toBe(true);
    await user.click(t.getByRole('button', { name: 'Back' }));
    await drawer('northwind');
  });

  it('offers no timeline and asks for no user events without dc:analytics.pii', async () => {
    const userIds: string[] = [];
    server.events.on('request:start', ({ request }) => {
      if (request.method !== 'POST' || !request.url.endsWith('/analytics:query')) return;
      void request
        .clone()
        .text()
        .then((t) => {
          if (t.includes('user_id')) userIds.push(t);
        });
    });
    await open('/product/workspaces?account=acme/northwind', { user: 1 });
    const d = await drawer('northwind');
    expect(await d.findAllByText('import_started')).not.toHaveLength(0);
    expect(d.queryByRole('button', { name: 'Timeline' })).toBeNull();
    await open('/product/workspaces?account=acme/northwind&user=u_1000&uname=Ada%20Berg', {
      user: 1,
    });
    const t = await drawer('Timeline of Ada Berg');
    expect(await t.findByText(/analytics\.pii/)).toBeVisible();
    expect(userIds).toEqual([]);
  });

  it('has no serious accessibility violations', async () => {
    await open('/product/workspaces?account=acme/pinecrest');
    const d = await drawer('pinecrest');
    await d.findByRole('group', { name: 'Weekly active users' });
    expect(await runAxe(document.body)).toEqual([]);
  });
});

describe('Workspaces Live events (DT6b I5, PA-FR-39)', () => {
  const panel = async () => within(await screen.findByRole('region', { name: 'Live events' }));

  it('streams the newest events with the workspace names', async () => {
    await open('/product/workspaces');
    const p = await panel();
    const list = within(await p.findByRole('list', { name: 'Events' }));
    expect(list.getAllByRole('listitem')).toHaveLength(12);
    const first = list.getAllByRole('listitem')[0] as HTMLElement;
    expect(first).toHaveTextContent('import_started');
    await waitFor(() => {
      expect(first).toHaveTextContent('northwind');
    });
    expect(p.getByRole('button', { name: 'Streaming' })).toBeVisible();
  });

  it('says the analytics storage is not set up when the store answers 503', async () => {
    server.use(
      http.post('/api/v1/analytics\\:query', () =>
        problem(503, 'service_unavailable', 'Service unavailable'),
      ),
    );
    await open('/product/workspaces');
    const p = await panel();
    expect(await p.findByText("Analytics storage isn't set up on this server")).toBeVisible();
    expect(p.queryByText('Loading')).toBeNull();
  });

  it('pauses and resumes, and stops asking while paused', async () => {
    const user = userEvent.setup();
    let polls = 0;
    server.use(
      http.post('/api/v1/analytics\\:query', async ({ request }) => {
        const body = (await request.clone().json()) as { kind: string };
        if (body.kind === 'live') polls += 1;
        return HttpResponse.json({ kind: 'live', events: [], cursor: null, meta: {} });
      }),
    );
    await open('/product/workspaces');
    const p = await panel();
    await p.findByText('No events yet');
    await user.click(p.getByRole('button', { name: 'Streaming' }));
    expect(p.getByRole('button', { name: 'Paused' })).toHaveAttribute('aria-pressed', 'true');
    const before = polls;
    await new Promise((r) => setTimeout(r, 50));
    expect(polls).toBe(before);
    await user.click(p.getByRole('button', { name: 'Paused' }));
    expect(p.getByRole('button', { name: 'Streaming' })).toBeVisible();
  });

  it('filters by event name', async () => {
    const user = userEvent.setup();
    await open('/product/workspaces');
    const p = await panel();
    const list = within(await p.findByRole('list', { name: 'Events' }));
    await user.click(p.getByRole('combobox', { name: 'Event' }));
    await user.click(await screen.findByRole('option', { name: 'import_captured' }));
    expect(list.getAllByRole('listitem')).toHaveLength(2);
  });

  it('notes that the list is a sample when a poll fills its page', async () => {
    const event = (n: number) => ({
      uuid: `00000000-0000-7000-8000-${String(n).padStart(12, '0')}`,
      timestamp: new Date(Date.UTC(2026, 9, 19, 13, 0, 0, n * 10)).toISOString(),
      event: 'source_linked',
      path: '/',
      country: 'US',
      device_type: 'desktop',
      referrer_domain: '',
    });
    let call = 0;
    server.use(
      http.post('/api/v1/analytics\\:query', async ({ request }) => {
        const body = (await request.clone().json()) as { kind: string; limit?: number };
        if (body.kind !== 'live') return problem(404, 'not_found', 'x');
        call += 1;
        const start = call * 1000;
        return HttpResponse.json({
          kind: 'live',
          events: Array.from({ length: call === 1 ? 3 : (body.limit ?? 100) }, (_, i) =>
            event(start + i),
          ),
          cursor: `${String(call)}:x`,
          meta: {},
        });
      }),
    );
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'], shouldAdvanceTime: true });
    try {
      await open('/product/workspaces');
      const p = await panel();
      await p.findByRole('list', { name: 'Events' });
      expect(p.queryByText(/More than 20 events a second/)).toBeNull();
      await vi.advanceTimersByTimeAsync(5_000);
      expect(await p.findByText(/More than 20 events a second/)).toBeVisible();
    } finally {
      vi.useRealTimers();
    }
  });
});
