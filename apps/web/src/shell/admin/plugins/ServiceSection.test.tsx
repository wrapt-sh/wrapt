import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import { addMockPlugin, addMockServicePlugin, resetMockPlugins } from '@/mocks/plugins';
import { endMockSession, resetMockState } from '@/mocks/state';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { warningLines } from './service-model';

const server = setupServer(...handlers);
let signed: MockSignedIn;
interface Seen {
  method: string;
  path: string;
  headers: Headers;
}
const seen: Seen[] = [];
const count = (method: string, path: string) =>
  seen.filter((r) => r.method === method && r.path === path).length;

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  resetMockPlugins();
  addMockServicePlugin('acme.scoring');
  addMockServicePlugin('acme.enrich');
  addMockServicePlugin('acme.relay');
  signed = signInMock(0);
  seen.length = 0;
  takeNotifications();
  maintenanceStore.getState().setMaintenance({ read_only: false });
  onlineManager.setOnline(true);
  server.events.on('request:start', ({ request }) => {
    const { pathname } = new URL(request.url);
    if (!pathname.startsWith('/api/v1/plugins')) return;
    seen.push({ method: request.method, path: pathname, headers: request.headers });
  });
});
afterEach(() => {
  server.resetHandlers();
  server.events.removeAllListeners();
  endMockSession();
  setDataLayer(undefined);
  onlineManager.setOnline(true);
});

const mount = (role: 'admin' | 'member' = 'admin') =>
  renderShell('/admin/plugins', { role, api: signed.api });
const table = () => screen.findByRole('table', { name: 'Plugins', hidden: true });

async function openService(user: ReturnType<typeof userEvent.setup>, id: string) {
  await mount();
  await user.click(within(await table()).getByText(id));
  const drawer = within(await screen.findByRole('dialog'));
  return { drawer, service: within(await drawer.findByRole('region', { name: 'Service' })) };
}

const deliveries = (drawer: Awaited<ReturnType<typeof openService>>['drawer']) =>
  within(drawer.getByRole('region', { name: 'Deliveries' }));

describe('Admin › Plugins › Service section: what it shows', () => {
  it('is in the drawer of a service plugin only', async () => {
    const user = userEvent.setup();
    await mount();
    await user.click(within(await table()).getByText('tasks'));
    const drawer = within(await screen.findByRole('dialog'));
    expect(drawer.getByRole('region', { name: 'Requires' })).toBeVisible();
    expect(drawer.queryByRole('region', { name: 'Service' })).toBeNull();
    expect(count('GET', '/api/v1/plugins/tasks/service')).toBe(0);
  });

  it('is not in the drawer of a runner plugin, although its tier is service', async () => {
    addMockPlugin({
      id: 'acme.runner',
      name: 'Acme Runner',
      version: '1.0.0',
      tier: 'service',
      kind: 'runner',
      state: 'enabled',
      removable: true,
      core: false,
      requires: [],
      marketplace: 'acme-plugins',
      updated_at: '2026-11-24T09:00:00Z',
    });
    const user = userEvent.setup();
    await mount();
    await user.click(within(await table()).getByText('acme.runner'));
    const drawer = within(await screen.findByRole('dialog'));
    expect(drawer.getByRole('region', { name: 'Requires' })).toBeVisible();
    expect(drawer.queryByRole('region', { name: 'Service' })).toBeNull();
    expect(count('GET', '/api/v1/plugins/acme.runner/service')).toBe(0);
  });

  it('shows the endpoint, a healthy pill with the last check, and the panel links', async () => {
    const user = userEvent.setup();
    const { service } = await openService(user, 'acme.scoring');
    expect(service.getByText('https://scoring.acme.example')).toBeVisible();
    expect(service.getByText('Healthy')).toBeVisible();
    expect(service.getByText(/^Checked /)).toBeVisible();
    const link = service.getByRole('link', { name: 'Scoring overview' });
    expect(link).toHaveAttribute('href', '/plugins/acme.scoring/panels/overview');
  });

  it('shows what the plugin publishes and consumes, its data collections with their class, and its tools', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    const events = within(drawer.getByRole('region', { name: 'Events' }));
    expect(events.getByText('lead.scored')).toBeVisible();
    expect(events.getByText('crm.person.created')).toBeVisible();
    expect(events.getByText('crm.person.updated')).toBeVisible();
    const collections = within(drawer.getByRole('region', { name: 'Data collections' }));
    expect(collections.getByText('scores')).toBeVisible();
    expect(collections.getByText('crm.pii')).toBeVisible();
    expect(collections.getByText('model_runs')).toBeVisible();
    const tools = within(drawer.getByRole('region', { name: 'Tools' }));
    expect(tools.getByText('score_lead')).toBeVisible();
    expect(tools.getByText('explain_score')).toBeVisible();
    expect(tools.getByRole('button', { name: 'Refresh tools' })).toBeVisible();
  });

  it('says an unhealthy service is unhealthy, with why, and shows the warnings as notes', async () => {
    const user = userEvent.setup();
    const { service } = await openService(user, 'acme.enrich');
    expect(service.getByText('Unhealthy: timeout')).toBeVisible();
    expect(service.getByRole('alert')).toHaveTextContent(
      'Tool enrich_person_v2 ignored: not approved.',
    );
  });

  it('says a service that was never checked has no checks, panels, deliveries or tools', async () => {
    const user = userEvent.setup();
    const { drawer, service } = await openService(user, 'acme.relay');
    expect(service.getByText('Not checked yet')).toBeVisible();
    expect(service.getByText('Never checked')).toBeVisible();
    expect(service.queryByText(/^Panels:/)).toBeNull();
    expect(await deliveries(drawer).findByText('No deliveries yet.')).toBeVisible();
    expect(
      within(drawer.getByRole('region', { name: 'Tools' })).getByText('No tools'),
    ).toBeVisible();
  });

  it('says so when the service details cannot be read, and retries', async () => {
    let fail = true;
    server.use(
      http.get('/api/v1/plugins/acme.scoring/service', () =>
        fail
          ? HttpResponse.json(
              { type: 'about:blank', title: 'x', status: 500, code: 'internal' },
              { status: 500, headers: { 'Content-Type': 'application/problem+json' } },
            )
          : HttpResponse.json({
              status: 'healthy',
              consecutive_failures: 0,
              warnings: [],
              panels: [],
              events_publish: [],
              events_consume: [],
              data_collections: [],
              tools: [],
              endpoint: 'https://scoring.acme.example',
            }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(within(await table()).getByText('acme.scoring'));
    const drawer = within(await screen.findByRole('dialog'));
    expect(await drawer.findByText("Couldn't load the service details")).toBeVisible();
    fail = false;
    await user.click(drawer.getByRole('button', { name: 'Retry' }));
    expect(await drawer.findByText('Healthy')).toBeVisible();
  });
});

describe('Admin › Plugins › Service section: rotate credentials', () => {
  it('asks first, then shows the token and signing secret once', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    await user.click(drawer.getByRole('button', { name: 'Rotate credentials' }));
    const confirm = within(
      await screen.findByRole('dialog', { name: 'Rotate credentials for Lead Scoring?' }),
    );
    expect(count('POST', '/api/v1/plugins/acme.scoring:rotateCredentials')).toBe(0);
    await user.click(confirm.getByRole('button', { name: 'Rotate' }));

    const reveal = within(
      await screen.findByRole('dialog', { name: 'New credentials for Lead Scoring' }),
    );
    expect(reveal.getByText('Shown once')).toBeVisible();
    const token = reveal.getByText(/^hrn_plg_/);
    const secret = reveal.getByText(/^hrn_whs_/);
    expect(token).toBeVisible();
    expect(secret).toBeVisible();
    const sent = seen.find((r) => r.path === '/api/v1/plugins/acme.scoring:rotateCredentials');
    expect(sent?.method).toBe('POST');
    expect(sent?.headers.get('Idempotency-Key')).toBeTruthy();

    const copies = reveal.getAllByRole('button', { name: 'Copy' });
    expect(copies).toHaveLength(2);
    await user.click(copies[0] as HTMLElement);
    expect(await reveal.findByText('Copied.')).toBeVisible();

    await user.click(reveal.getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New credentials for Lead Scoring' })).toBeNull();
    });
    // Gone for good: nothing on the page still holds either value.
    expect(screen.queryByText(/hrn_plg_/)).toBeNull();
    expect(screen.queryByText(/hrn_whs_/)).toBeNull();
    expect(document.body.textContent).not.toMatch(/hrn_plg_|hrn_whs_/);
  });

  it('keeps neither the token nor the signing secret in the mutation cache once revealed or closed', async () => {
    const user = userEvent.setup();
    const { queryClient } = await renderShell('/admin/plugins', {
      role: 'admin',
      api: signed.api,
    });
    await user.click(within(await table()).getByText('acme.scoring'));
    const drawer = within(await screen.findByRole('dialog'));
    await drawer.findByRole('region', { name: 'Service' });
    await user.click(drawer.getByRole('button', { name: 'Rotate credentials' }));
    const confirm = within(
      await screen.findByRole('dialog', { name: 'Rotate credentials for Lead Scoring?' }),
    );
    await user.click(confirm.getByRole('button', { name: 'Rotate' }));
    const reveal = within(
      await screen.findByRole('dialog', { name: 'New credentials for Lead Scoring' }),
    );
    expect(reveal.getByText(/^hrn_plg_/)).toBeVisible();
    const held = () =>
      JSON.stringify(
        queryClient
          .getMutationCache()
          .getAll()
          .map((m) => m.state.data),
      );
    expect(held()).not.toMatch(/hrn_plg_|hrn_whs_/);
    await user.click(reveal.getByRole('button', { name: 'Done' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New credentials for Lead Scoring' })).toBeNull();
    });
    expect(held()).not.toMatch(/hrn_plg_|hrn_whs_/);
  });

  it('sends nothing when the confirmation is cancelled', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    await user.click(drawer.getByRole('button', { name: 'Rotate credentials' }));
    const confirm = within(
      await screen.findByRole('dialog', { name: 'Rotate credentials for Lead Scoring?' }),
    );
    await user.click(confirm.getByRole('button', { name: 'Cancel' }));
    expect(count('POST', '/api/v1/plugins/acme.scoring:rotateCredentials')).toBe(0);
    expect(screen.queryByText(/hrn_plg_/)).toBeNull();
  });
});

describe('Admin › Plugins › Service section: deliveries', () => {
  it('lists every delivery, newest first, and filters by status', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    const list = deliveries(drawer);
    expect(await list.findAllByRole('row')).toHaveLength(6);
    expect(list.getByRole('button', { name: 'All' })).toHaveAttribute('aria-pressed', 'true');
    await user.click(list.getByRole('button', { name: 'Dead' }));
    await waitFor(() => {
      expect(list.getAllByRole('row')).toHaveLength(2);
    });
    expect(list.getByText('HTTP 503')).toBeVisible();
    await user.click(list.getByRole('button', { name: 'Retrying' }));
    await waitFor(() => {
      expect(list.queryByText('HTTP 503')).toBeNull();
    });
    // The header row and the one retrying delivery.
    expect(await list.findAllByRole('row')).toHaveLength(2);
  });

  it('asks for 50 rows a page and says nothing else is waiting when the list ends', async () => {
    const urls: URL[] = [];
    server.events.on('request:start', ({ request }) => {
      const url = new URL(request.url);
      if (url.pathname.endsWith('/deliveries')) urls.push(url);
    });
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    const list = deliveries(drawer);
    expect(await list.findAllByRole('row')).toHaveLength(6);
    expect(urls[0]?.searchParams.get('limit')).toBe('50');
    expect(urls[0]?.searchParams.get('cursor')).toBeNull();
    expect(list.queryByRole('button', { name: 'Load more' })).toBeNull();
  });

  it('follows next_cursor with Load more, appends the page and resets on a filter change', async () => {
    const row = (n: number, status: string) => ({
      id: `019b0000-0000-7000-8000-0000000001${String(n)}0`,
      plugin_id: 'acme.enrich',
      event_id: `019b0000-0000-7000-8000-0000000002${String(n)}0`,
      event_type: `crm.event.n${String(n)}`,
      status,
      attempts: 1,
      created_at: '2026-11-24T07:30:00Z',
    });
    const all = [row(1, 'delivered'), row(2, 'delivered'), row(3, 'dead')];
    const urls: URL[] = [];
    server.use(
      http.get('/api/v1/plugins/acme.enrich/deliveries', ({ request }) => {
        const url = new URL(request.url);
        urls.push(url);
        const status = url.searchParams.get('status');
        const matching = all.filter((d) => status === null || d.status === status);
        const start = Number(url.searchParams.get('cursor') ?? 0);
        const items = matching.slice(start, start + 2);
        return HttpResponse.json({
          items,
          next_cursor: start + 2 < matching.length ? String(start + 2) : null,
        });
      }),
    );
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.enrich');
    const list = deliveries(drawer);
    await waitFor(() => {
      // The header row and the two rows of the first page.
      expect(list.getAllByRole('row')).toHaveLength(3);
    });
    expect(list.queryByText('crm.event.n3')).toBeNull();
    expect(urls[0]?.searchParams.get('limit')).toBe('50');
    await user.click(list.getByRole('button', { name: 'Load more' }));
    expect(await list.findByText('crm.event.n3')).toBeVisible();
    expect(list.getAllByRole('row')).toHaveLength(4);
    expect(urls.some((u) => u.searchParams.get('cursor') === '2')).toBe(true);
    expect(list.queryByRole('button', { name: 'Load more' })).toBeNull();

    await user.click(list.getByRole('button', { name: 'Dead' }));
    await waitFor(() => {
      expect(list.queryByText('crm.event.n1')).toBeNull();
    });
    expect(await list.findByText('crm.event.n3')).toBeVisible();
    const last = urls[urls.length - 1];
    expect(last?.searchParams.get('status')).toBe('dead');
    expect(last?.searchParams.get('cursor')).toBeNull();
  });

  it('names an empty filter', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.enrich');
    const list = deliveries(drawer);
    server.use(
      http.get('/api/v1/plugins/acme.enrich/deliveries', ({ request }) =>
        HttpResponse.json({
          items:
            new URL(request.url).searchParams.get('status') === null
              ? [
                  {
                    id: '019b0000-0000-7000-8000-0000000000a1',
                    plugin_id: 'acme.enrich',
                    event_id: '019b0000-0000-7000-8000-0000000000b1',
                    event_type: 'crm.person.created',
                    status: 'delivered',
                    attempts: 1,
                    created_at: '2026-11-24T07:30:00Z',
                  },
                ]
              : [],
        }),
      ),
    );
    await user.click(list.getByRole('button', { name: 'Dead' }));
    expect(await list.findByText('No delivery is dead.')).toBeVisible();
  });

  it('retries a dead delivery and shows the row as retrying', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    const list = deliveries(drawer);
    const dead = (await list.findByText('HTTP 503')).closest('tr');
    if (dead === null) throw new Error('no dead row');
    expect(within(dead).getByText('Dead')).toBeVisible();
    await user.click(within(dead).getByRole('button', { name: 'Retry' }));
    await waitFor(() => {
      expect(seen.filter((r) => r.method === 'POST' && r.path.endsWith(':retry'))).toHaveLength(1);
    });
    const sent = seen.find((r) => r.path.endsWith(':retry'));
    expect(sent?.path).toMatch(/^\/api\/v1\/plugins\/acme\.scoring\/deliveries\/[^/]+:retry$/);
    expect(sent?.headers.get('Idempotency-Key')).toBeTruthy();
    await waitFor(() => {
      expect(list.queryByRole('button', { name: 'Retry' })).toBeNull();
    });
    const table = within(list.getByRole('table'));
    expect(table.queryByText('Dead')).toBeNull();
    expect(table.getAllByText('Retrying')).toHaveLength(2);
    // The toast viewport drains the notification queue, so the toast itself is the evidence.
    expect(await screen.findByText('Delivery queued for retry')).toBeInTheDocument();
  });

  it('offers Retry on dead rows only', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    const list = deliveries(drawer);
    await list.findByText('HTTP 503');
    expect(list.getAllByRole('button', { name: 'Retry' })).toHaveLength(1);
  });
});

describe('Admin › Plugins › Service section: tools', () => {
  it('refreshes the tools and shows the warnings of the refresh', async () => {
    const user = userEvent.setup();
    const { drawer } = await openService(user, 'acme.scoring');
    const tools = within(drawer.getByRole('region', { name: 'Tools' }));
    await user.click(tools.getByRole('button', { name: 'Refresh tools' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/acme.scoring:refreshTools')).toBe(1);
    });
    expect(
      await within(drawer.getByRole('region', { name: 'Service' })).findByText(
        'Tool score_lead_beta ignored: not approved.',
      ),
    ).toBeVisible();
    expect(tools.getByText('score_lead')).toBeVisible();
    expect(
      await screen.findByText('Tools refreshed from scoring.acme.example'),
    ).toBeInTheDocument();
  });
});

describe('Admin › Plugins › Service section: who sees it', () => {
  it('never reaches a person who is not an admin', async () => {
    await mount('member');
    await waitFor(() => {
      expect(screen.queryByRole('table', { name: 'Plugins', hidden: true })).toBeNull();
    });
    expect(screen.queryByRole('region', { name: 'Service' })).toBeNull();
    expect(count('GET', '/api/v1/plugins/acme.scoring/service')).toBe(0);
  });
});

describe('warningLines', () => {
  it('names each tool warning of the server', () => {
    expect(
      warningLines([
        { tool: 'a', reason: 'not_approved' },
        { tool: 'b', reason: 'invalid_schema' },
        { tool: 'c', reason: 'duplicate' },
        { tool: 'd', reason: 'name_too_long' },
        { tool: '', reason: 'unnamed_tool' },
        { tool: 'e', reason: 'too_many_tools' },
        { tool: 'f', reason: 'not_served' },
        { tool: 'g', reason: 'something_new' },
      ]),
    ).toEqual([
      'Tool a ignored: not approved.',
      'Tool b ignored: its input schema is invalid.',
      'Tool c ignored: listed twice.',
      'Tool d ignored: its name is too long.',
      'A tool without a name was ignored.',
      'Tool e ignored: the service offers too many tools.',
      'Approved tool f was not returned by the service.',
      'Tool g: something_new.',
    ]);
  });

  it('keeps a plain text warning and drops what it cannot read', () => {
    expect(warningLines(['Plain note.', 5, null, {}])).toEqual(['Plain note.']);
    expect(warningLines(undefined)).toEqual([]);
    expect(warningLines({ not: 'a list' })).toEqual([]);
  });
});
