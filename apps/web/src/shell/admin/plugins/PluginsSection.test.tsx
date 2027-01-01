import { onlineManager, QueryObserver } from '@tanstack/react-query';
import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { takeNotifications } from '@/data/notify';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { addMockFixedPlugin, resetMockPlugins } from '@/mocks/plugins';
import { endMockSession, resetMockState } from '@/mocks/state';
import { pluginAvailabilityQuery, type PluginAvailabilityList } from '@/shell/plugins/queries';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { pluginsQuery } from './api';

const server = setupServer(...handlers);
let signed: MockSignedIn;
interface Seen {
  method: string;
  path: string;
  headers: Headers;
  body: string;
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
  signed = signInMock(0);
  seen.length = 0;
  takeNotifications();
  maintenanceStore.getState().setMaintenance({ read_only: false });
  onlineManager.setOnline(true);
  server.events.on('request:start', ({ request }) => {
    const { pathname } = new URL(request.url);
    if (!pathname.startsWith('/api/v1/plugins')) return;
    void request
      .clone()
      .text()
      .then((body) => {
        seen.push({ method: request.method, path: pathname, headers: request.headers, body });
      });
  });
});
afterEach(() => {
  server.resetHandlers();
  server.events.removeAllListeners();
  endMockSession();
  setDataLayer(undefined);
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
});

const mount = () => renderShell('/admin/plugins', { role: 'admin', api: signed.api });
// `hidden`: while a drawer is open the page behind it is inert and so not in the accessibility tree.
const table = () => screen.findByRole('table', { name: 'Plugins', hidden: true });

async function openPlugin(user: ReturnType<typeof userEvent.setup>, id: string) {
  await user.click(within(await table()).getByText(id));
  return screen.findByRole('dialog');
}

function refusal(status: number, code: string, extra: Record<string, unknown> = {}) {
  return HttpResponse.json(
    { type: `https://wrapt.example/problems/${code}`, title: code, status, code, ...extra },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );
}
const conflict = (moduleCode: string, extra: Record<string, unknown> = {}) =>
  refusal(409, 'conflict', { module_code: moduleCode, ...extra });

const view = (id: string, name: string, over: Record<string, unknown> = {}) => ({
  id,
  name,
  version: '0.1.0',
  tier: 'native',
  kind: 'module',
  state: 'enabled',
  removable: false,
  core: false,
  requires: [],
  marketplace: 'first-party',
  updated_at: '2026-11-20T10:00:00Z',
  ...over,
});

describe('Admin › Plugins: newer and withdrawn versions', () => {
  const from = { marketplace: 'wrapt-official', tier: 'process', removable: true };

  it('marks them in the list, counts the updates and opens the review from the drawer', async () => {
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({
          items: [
            view('loops', 'Loops', { core: true }),
            view('ledger', 'Ledger', { ...from, update: '0.2.0', withdrawn: true }),
            view('bookings', 'Bookings', { ...from, update: '1.1.0' }),
            view('survey-forms', 'Surveys', { ...from, withdrawn: true }),
          ],
        }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    const cell = await within(await table()).findByText('ledger');
    const row = within(cell.closest('tr') as HTMLElement);
    expect(row.getByText('Withdrawn')).toBeVisible();
    expect(row.getByText('0.2.0 is there')).toBeVisible();
    expect(screen.getByText('2 updates')).toBeVisible();
    // A program has a plain name here, the one of the review.
    expect(row.getByText(/· program$/)).toBeVisible();

    let drawer = within(await openPlugin(user, 'bookings'));
    expect(drawer.getByText('Version 1.1.0 is there.')).toBeVisible();
    expect(drawer.getByText(/^Removable plugin · .* · program$/)).toBeVisible();
    await user.click(drawer.getByRole('button', { name: 'Close' }));
    drawer = within(await openPlugin(user, 'survey-forms'));
    expect(drawer.getByText('The publisher withdrew 0.1.0.')).toBeVisible();
    expect(drawer.getByText(/There is no newer version yet\./)).toBeVisible();
    expect(drawer.queryByRole('button', { name: /^Update to/ })).toBeNull();
    await user.click(drawer.getByRole('button', { name: 'Close' }));
    drawer = within(await openPlugin(user, 'ledger'));
    await user.click(drawer.getByRole('button', { name: 'Update to 0.2.0' }));
    const review = within(await screen.findByRole('dialog', { name: 'Update Ledger' }));
    expect(await review.findByRole('button', { name: 'Update to 0.2.0' })).toBeVisible();
    expect(review.getByText('Program')).toBeVisible();
  });
});

describe('Admin › Plugins: the list', () => {
  it('shows a loading state, then every plugin with its state and Core or Removable', async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get('/api/v1/plugins', async () => {
        await gate;
        return HttpResponse.json({
          items: [
            view('loops', 'Loops', { core: true }),
            view('tasks', 'Tasks'),
            view('ledger', 'Ledger', { state: 'maintenance', removable: true }),
          ],
        });
      }),
    );
    await mount();
    expect(await screen.findByText(/Loading plugins/)).toBeVisible();
    release();
    const rows = within(await table());
    const loops = rows.getByText('loops').closest('tr');
    const tasks = rows.getByText('tasks').closest('tr');
    const ledger = rows.getByText('ledger').closest('tr');
    expect(loops).not.toBeNull();
    expect(within(loops as HTMLElement).getByText('Core')).toBeVisible();
    expect(within(loops as HTMLElement).getByText('Enabled')).toBeVisible();
    expect(within(tasks as HTMLElement).getByText('Not removable')).toBeVisible();
    expect(within(ledger as HTMLElement).getByText('Removable')).toBeVisible();
    expect(within(ledger as HTMLElement).getByText('Maintenance')).toBeVisible();
    expect(screen.getByText(/2 enabled of 3 installed · 1 core/)).toBeVisible();
  });

  it('shows the install of the mock: 18 plugins, 15 enabled', async () => {
    await mount();
    await table();
    expect(await screen.findByText(/15 enabled of 18 installed · 3 core/)).toBeVisible();
  });

  it('says so when the list cannot be read, and retries', async () => {
    let fail = true;
    server.use(
      http.get('/api/v1/plugins', () =>
        fail ? refusal(500, 'internal') : HttpResponse.json({ items: [view('tasks', 'Tasks')] }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    expect(await screen.findByText("Couldn't load plugins")).toBeVisible();
    fail = false;
    await user.click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('table', { name: 'Plugins' })).toBeVisible();
  });

  it('shows an empty state when nothing is installed', async () => {
    server.use(http.get('/api/v1/plugins', () => HttpResponse.json({ items: [] })));
    await mount();
    expect(await screen.findByText('No plugins installed')).toBeVisible();
  });

  it('filters by state, with a count on each chip', async () => {
    const user = userEvent.setup();
    await mount();
    await table();
    const maintenance = await screen.findByRole('button', { name: 'Maintenance 1' });
    expect(screen.getByRole('button', { name: 'All 18' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: 'Enabled 15' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Disabled 1' })).toBeVisible();
    expect(screen.getByRole('button', { name: 'Purged 1' })).toBeVisible();
    await user.click(maintenance);
    expect(maintenance).toHaveAttribute('aria-pressed', 'true');
    const rows = within(await table());
    expect(rows.getByText('ledger')).toBeVisible();
    expect(rows.queryByText('tasks')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Purged 1' }));
    expect(within(await table()).getByText('legacy-import')).toBeVisible();
  });
});

describe('Admin › Plugins: the drawer', () => {
  it('opens from a row with what it requires, what requires it and the modules it provides', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'web-analytics'));
    const requires = within(drawer.getByRole('region', { name: 'Requires' }));
    expect(requires.getByText('Nothing')).toBeVisible();
    const dependents = within(drawer.getByRole('region', { name: 'Dependents' }));
    expect(dependents.getByText('No plugin requires it')).toBeVisible();
    expect(drawer.getByRole('region', { name: 'Modules' })).toBeVisible();
    expect(drawer.getByText('Removable plugin · module · native')).toBeVisible();
  });

  it('lists every dependent and says why Disable is off', async () => {
    // No first-party manifest `requires` a removable plugin any more, so the edge is a fixture.
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({
          items: [
            view('analytics', 'Analytics', { removable: true }),
            view('fixture-dependent', 'Fixture dependent', { requires: ['analytics'] }),
          ],
        }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'analytics'));
    const dependents = within(drawer.getByRole('region', { name: 'Dependents' }));
    expect(dependents.getByText('Fixture dependent')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Disable' })).toBeDisabled();
    expect(drawer.getByText('Disable: Required by Fixture dependent.')).toBeVisible();
    // Remove is offered for a removable plugin but held by the same dependent.
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeDisabled();
  });

  it('offers Remove for Analytics, which no plugin requires any more', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'analytics'));
    const dependents = within(drawer.getByRole('region', { name: 'Dependents' }));
    expect(dependents.getByText('No plugin requires it')).toBeVisible();
    expect(drawer.getByText('Removable plugin · module · native')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Disable' })).toBeEnabled();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeEnabled();
  });

  it('names the place that another plugin has, in the list and in the drawer', async () => {
    const user = userEvent.setup();
    const pluginRefusals = new Map([['notes', [{ point: 'acme.skin', holder: 'Boards' }]]]);
    await renderShell('/admin/plugins', { role: 'admin', api: signed.api, pluginRefusals });
    const row = within(await table())
      .getByText('notes')
      .closest('tr');
    expect(within(row as HTMLElement).getByText('Partly loaded')).toBeVisible();
    expect(screen.getAllByText('Partly loaded')).toHaveLength(1);
    const drawer = within(await openPlugin(user, 'notes'));
    expect(drawer.getByText('Part of Notes is not shown')).toBeVisible();
    expect(drawer.getByText(/^“acme.skin” takes one plugin, and Boards/)).toHaveTextContent(
      '“acme.skin” takes one plugin, and Boards already has it. The rest of Notes works.',
    );
  });

  it('gives a core plugin no Disable and no Remove', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'loops'));
    expect(drawer.getByText('Core plugin. It cannot be switched off.')).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Disable' })).toBeNull();
    expect(drawer.queryByRole('button', { name: 'Remove' })).toBeNull();
    expect(drawer.queryByRole('button', { name: 'Enable' })).toBeNull();
  });

  it('says a first-party plugin is not removable and hides Remove', async () => {
    addMockFixedPlugin();
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'fixture-fixed'));
    expect(
      drawer.getByText(
        'Not removable yet: other parts of Wrapt still depend on it. Disable is the switch.',
      ),
    ).toBeVisible();
    expect(drawer.queryByRole('button', { name: 'Remove' })).toBeNull();
    expect(drawer.getByRole('button', { name: 'Disable' })).toBeEnabled();
  });
});

describe('Admin › Plugins: Disable, Enable and Remove', () => {
  it('asks before Disable, sends nothing on Cancel, and sends one keyed request on confirm', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'tasks'));
    await user.click(drawer.getByRole('button', { name: 'Disable' }));
    const dialog = await screen.findByRole('dialog', { name: 'Switch off Tasks?' });
    expect(
      within(dialog).getByText('Its screens, API, tools and jobs stop for everyone. Data is kept.'),
    ).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    expect(count('POST', '/api/v1/plugins/tasks:disable')).toBe(0);

    await user.click(
      within(await screen.findByRole('dialog', { name: 'Tasks' })).getByRole('button', {
        name: 'Disable',
      }),
    );
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Switch off Tasks?' })).getByRole('button', {
        name: 'Disable',
      }),
    );
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/tasks:disable')).toBe(1);
    });
    const post = seen.find((r) => r.method === 'POST');
    expect(post?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(await screen.findByText('Tasks is switched off. Its data is kept.')).toBeVisible();
    const row = within(await table())
      .getByText('tasks')
      .closest('tr');
    await waitFor(() => {
      expect(within(row as HTMLElement).getByText('Disabled')).toBeVisible();
    });
  });

  it('says why Enable is off while a required plugin is not enabled', async () => {
    const user = userEvent.setup();
    await mount();
    await user.click(await screen.findByRole('button', { name: 'Disabled 1' }));
    const drawer = within(await openPlugin(user, 'survey-forms'));
    // Needs Ledger, which is in maintenance: Enable is off with the reason.
    expect(drawer.getByRole('button', { name: 'Enable' })).toBeDisabled();
    expect(drawer.getByText('Enable: Needs Ledger enabled first.')).toBeVisible();
  });

  it('enables a plugin whose requirements are on, with no confirmation', async () => {
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({ items: [view('notes', 'Notes', { state: 'disabled' })] }),
      ),
      http.post('/api/v1/plugins/:id\\:enable', () => HttpResponse.json(view('notes', 'Notes'))),
    );
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'notes'));
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/notes:enable')).toBe(1);
    });
    expect(screen.queryByRole('dialog', { name: /Enable/ })).toBeNull();
    expect(await screen.findByText('Notes is enabled')).toBeVisible();
  });

  it('asks before Remove and puts the plugin in maintenance', async () => {
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({
          items: [view('survey-forms', 'Survey forms', { state: 'disabled', removable: true })],
        }),
      ),
      http.post('/api/v1/plugins/:id\\:remove', () =>
        HttpResponse.json(
          view('survey-forms', 'Survey forms', { state: 'maintenance', removable: true }),
        ),
      ),
    );
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'survey-forms'));
    await user.click(drawer.getByRole('button', { name: 'Remove' }));
    const dialog = await screen.findByRole('dialog', { name: 'Remove Survey forms?' });
    expect(count('POST', '/api/v1/plugins/survey-forms:remove')).toBe(0);
    await user.click(within(dialog).getByRole('button', { name: 'Remove' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/survey-forms:remove')).toBe(1);
    });
    expect(
      await screen.findByText('Survey forms is in maintenance. Purge deletes its data later.'),
    ).toBeVisible();
  });

  it('offers Remove for Meetings, a removable first-party plugin, and no Purge while enabled', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'meetings'));
    expect(drawer.getByText('Removable plugin · module · native')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeEnabled();
    expect(drawer.queryByRole('button', { name: 'Purge data…' })).toBeNull();
    expect(drawer.queryByText(/Not removable yet/)).toBeNull();
  });

  it('offers Remove for Boards, a removable first-party plugin (PL7), and no Purge while enabled', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'boards'));
    expect(drawer.getByText('Removable plugin · module · native')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeEnabled();
    expect(drawer.queryByRole('button', { name: 'Purge data…' })).toBeNull();
  });

  it('offers Remove for Revenue, removable since PL7, and no Purge while enabled', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'revenue'));
    expect(drawer.getByText('Removable plugin · module · native')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeEnabled();
    expect(drawer.queryByRole('button', { name: 'Purge data…' })).toBeNull();
  });

  it('offers Remove for Mail, removable since PL7, and no Purge while enabled', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'mail'));
    expect(drawer.getByText('Removable plugin · module · native')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeEnabled();
    expect(drawer.queryByRole('button', { name: 'Purge data…' })).toBeNull();
  });

  it('offers Remove for A/B Tests, removable since PL7, and no Purge while enabled', async () => {
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'ab-tests'));
    expect(drawer.getByText('Removable plugin · module · native')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeEnabled();
    expect(drawer.queryByRole('button', { name: 'Purge data…' })).toBeNull();
  });

  it('shows the 409 plugin_required_by message and keeps the row', async () => {
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({ items: [view('tasks', 'Tasks'), view('crm', 'CRM')] }),
      ),
      http.post('/api/v1/plugins/:id\\:disable', () =>
        conflict('plugin_required_by', { required_by: ['crm'] }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'tasks'));
    await user.click(drawer.getByRole('button', { name: 'Disable' }));
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Switch off Tasks?' })).getByRole('button', {
        name: 'Disable',
      }),
    );
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent("Couldn't switch off Tasks");
    expect(alert).toHaveTextContent(
      "Can't switch off Tasks: CRM requires it. Switch those off first.",
    );
    expect(screen.queryByRole('dialog', { name: 'Switch off Tasks?' })).toBeNull();
    const row = within(await table())
      .getByText('tasks')
      .closest('tr');
    expect(within(row as HTMLElement).getByText('Enabled')).toBeVisible();
    expect(takeNotifications()).toEqual([]);
    // The buttons are back for another try.
    expect(
      within(screen.getByRole('dialog', { name: 'Tasks' })).getByRole('button', {
        name: 'Disable',
      }),
    ).toBeEnabled();
  });

  it('turns the buttons off while a change runs', async () => {
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get('/api/v1/plugins', () => HttpResponse.json({ items: [view('tasks', 'Tasks')] })),
      http.post('/api/v1/plugins/:id\\:disable', async () => {
        await gate;
        return HttpResponse.json(view('tasks', 'Tasks', { state: 'disabled' }));
      }),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'tasks')).getByRole('button', { name: 'Disable' }),
    );
    const confirm = within(
      await screen.findByRole('dialog', { name: 'Switch off Tasks?' }),
    ).getByRole('button', { name: 'Disable' });
    await user.click(confirm);
    await waitFor(() => {
      expect(confirm).toBeDisabled();
    });
    release();
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Switch off Tasks?' })).toBeNull();
    });
  });

  it('shows a refused write without admin rights as such', async () => {
    server.use(
      http.get('/api/v1/plugins', () => HttpResponse.json({ items: [view('tasks', 'Tasks')] })),
      http.post('/api/v1/plugins/:id\\:disable', () => refusal(403, 'forbidden')),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'tasks')).getByRole('button', { name: 'Disable' }),
    );
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Switch off Tasks?' })).getByRole('button', {
        name: 'Disable',
      }),
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'You need admin rights to change plugins.',
    );
  });
});

describe('Admin › Plugins: availability refresh', () => {
  const availability = (tasks: 'enabled' | 'disabled'): PluginAvailabilityList => ({
    items: [{ id: 'tasks', state: tasks }],
  });

  it('refreshes the list and the availability after a change, even when an older read answers late', async () => {
    let tasks: 'enabled' | 'disabled' = 'enabled';
    let reads = 0;
    let release: () => void = () => undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({ items: [view('tasks', 'Tasks', { state: tasks })] }),
      ),
      http.post('/api/v1/plugins/:id\\:disable', () => {
        tasks = 'disabled';
        return HttpResponse.json(view('tasks', 'Tasks', { state: tasks }));
      }),
      http.get('/api/v1/plugins/availability', async () => {
        reads += 1;
        if (reads === 1) {
          // The read that started before the change: it answers late, with the old state.
          await gate;
          return HttpResponse.json(availability('enabled'));
        }
        return HttpResponse.json(availability(tasks));
      }),
    );
    const user = userEvent.setup();
    const { queryClient } = await mount();
    const observer = new QueryObserver(queryClient, pluginAvailabilityQuery(signed.api));
    const unsubscribe = observer.subscribe(() => undefined);
    try {
      await waitFor(() => {
        expect(reads).toBe(1);
      });
      await user.click(
        within(await openPlugin(user, 'tasks')).getByRole('button', { name: 'Disable' }),
      );
      await user.click(
        within(await screen.findByRole('dialog', { name: 'Switch off Tasks?' })).getByRole(
          'button',
          { name: 'Disable' },
        ),
      );
      await waitFor(() => {
        expect(count('POST', '/api/v1/plugins/tasks:disable')).toBe(1);
      });
      expect(await screen.findByText('Tasks is switched off. Its data is kept.')).toBeVisible();
      // The change is done while the first availability read is still open. It answers late with
      // the old state; the bound invalidation then reads again, so the cache ends on the new one.
      release();
      await waitFor(() => {
        expect(reads).toBeGreaterThanOrEqual(2);
      });
      await waitFor(() => {
        expect(
          queryClient.getQueryData<PluginAvailabilityList>(
            pluginAvailabilityQuery(signed.api).queryKey,
          )?.items[0]?.state,
        ).toBe('disabled');
      });
      await new Promise((resolve) => setTimeout(resolve, 50));
      expect(
        queryClient.getQueryData<PluginAvailabilityList>(
          pluginAvailabilityQuery(signed.api).queryKey,
        )?.items[0]?.state,
      ).toBe('disabled');
      const row = within(await table())
        .getByText('tasks')
        .closest('tr');
      await waitFor(() => {
        expect(within(row as HTMLElement).getByText('Disabled')).toBeVisible();
      });
      expect(
        queryClient.getQueryData<{ items: { state: string }[] }>(pluginsQuery(signed.api).queryKey)
          ?.items[0]?.state,
      ).toBe('disabled');
    } finally {
      unsubscribe();
    }
  });

  it('reads both again after a refusal that follows an external change', async () => {
    let tasks: 'enabled' | 'disabled' = 'enabled';
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({ items: [view('tasks', 'Tasks', { state: tasks })] }),
      ),
      http.get('/api/v1/plugins/availability', () => HttpResponse.json(availability(tasks))),
      http.post('/api/v1/plugins/:id\\:disable', () => {
        // Another admin got there first.
        tasks = 'disabled';
        return conflict('plugin_invalid_state');
      }),
    );
    const user = userEvent.setup();
    const { queryClient } = await mount();
    const observer = new QueryObserver(queryClient, pluginAvailabilityQuery(signed.api));
    const unsubscribe = observer.subscribe(() => undefined);
    try {
      await waitFor(() => {
        expect(count('GET', '/api/v1/plugins/availability')).toBeGreaterThan(0);
        expect(count('GET', '/api/v1/plugins')).toBeGreaterThan(0);
      });
      const listReads = count('GET', '/api/v1/plugins');
      const availabilityReads = count('GET', '/api/v1/plugins/availability');
      await user.click(
        within(await openPlugin(user, 'tasks')).getByRole('button', { name: 'Disable' }),
      );
      await user.click(
        within(await screen.findByRole('dialog', { name: 'Switch off Tasks?' })).getByRole(
          'button',
          { name: 'Disable' },
        ),
      );
      expect(await screen.findByRole('alert')).toHaveTextContent(
        'Tasks changed while you were looking. Reload and try again.',
      );
      await waitFor(() => {
        expect(count('GET', '/api/v1/plugins')).toBeGreaterThan(listReads);
        expect(count('GET', '/api/v1/plugins/availability')).toBeGreaterThan(availabilityReads);
      });
      const row = within(await table())
        .getByText('tasks')
        .closest('tr');
      await waitFor(() => {
        expect(within(row as HTMLElement).getByText('Disabled')).toBeVisible();
      });
    } finally {
      unsubscribe();
    }
  });
});

describe('Admin › Plugins: Purge', () => {
  async function openPurge(user: ReturnType<typeof userEvent.setup>) {
    await mount();
    await user.click(await screen.findByRole('button', { name: 'Maintenance 1' }));
    const drawer = within(await openPlugin(user, 'ledger'));
    await user.click(drawer.getByRole('button', { name: 'Purge data…' }));
    return screen.findByRole('dialog', { name: 'Purge Ledger?' });
  }

  it('keeps the button off until the id is typed, then posts the confirmation', async () => {
    const user = userEvent.setup();
    const dialog = within(await openPurge(user));
    expect(dialog.getByText("This deletes the plugin's data. It cannot be undone.")).toBeVisible();
    const go = dialog.getByRole('button', { name: 'Purge data' });
    expect(go).toBeDisabled();
    const input = dialog.getByLabelText('Type ledger to confirm');
    await user.type(input, 'ledge');
    expect(go).toBeDisabled();
    await user.type(input, 'r');
    expect(go).toBeEnabled();
    await user.click(go);
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/ledger:purge')).toBe(1);
    });
    expect(JSON.parse(seen.find((r) => r.path.endsWith(':purge'))?.body ?? '{}')).toEqual({
      confirm: 'ledger',
    });
    expect(await screen.findByText('Ledger purged. Its data is deleted.')).toBeVisible();
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Purge Ledger?' })).toBeNull();
    });
  });

  it('removes Meetings, then purges it only after its id is typed', async () => {
    const user = userEvent.setup();
    await mount();
    const removable = within(await openPlugin(user, 'meetings'));
    await user.click(removable.getByRole('button', { name: 'Remove' }));
    const confirm = await screen.findByRole('dialog', { name: 'Remove Meetings?' });
    await user.click(within(confirm).getByRole('button', { name: 'Remove' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/meetings:remove')).toBe(1);
    });
    expect(
      await screen.findByText('Meetings is in maintenance. Purge deletes its data later.'),
    ).toBeVisible();
    // The drawer stays open: in maintenance it offers Purge, with the typed confirmation.
    await user.click(await removable.findByRole('button', { name: 'Purge data…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Purge Meetings?' }));
    const go = dialog.getByRole('button', { name: 'Purge data' });
    expect(go).toBeDisabled();
    await user.type(dialog.getByLabelText('Type meetings to confirm'), 'meetings');
    expect(go).toBeEnabled();
    await user.click(go);
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/meetings:purge')).toBe(1);
    });
    expect(JSON.parse(seen.find((r) => r.path.endsWith('meetings:purge'))?.body ?? '{}')).toEqual({
      confirm: 'meetings',
    });
  });

  it('lists every blocker of a refused purge and stays open', async () => {
    server.use(
      http.post('/api/v1/plugins/:id\\:purge', () =>
        conflict('privacy_request_open', {
          blockers: [
            { code: 'privacy_request_open', count: 2 },
            { code: 'plugin_legal_hold', count: 1 },
            { code: 'plugin_external_deletion_pending', count: 14, store: 'the ledger bucket' },
            { code: 'plugin_purge_unsupported' },
          ],
        }),
      ),
    );
    const user = userEvent.setup();
    const dialog = within(await openPurge(user));
    await user.type(dialog.getByLabelText('Type ledger to confirm'), 'ledger');
    await user.click(dialog.getByRole('button', { name: 'Purge data' }));
    const alert = within(await dialog.findByRole('alert'));
    expect(alert.getByText('Nothing was purged.')).toBeVisible();
    expect(alert.getAllByRole('listitem')).toHaveLength(4);
    expect(
      alert.getByText(
        "A privacy request that may touch Ledger's data is open (2). Finish it first.",
      ),
    ).toBeVisible();
    expect(
      alert.getByText(
        "A legal hold applies to Ledger's data (1). Purge stays blocked until it is released.",
      ),
    ).toBeVisible();
    expect(
      alert.getByText(
        'Cleanup in the ledger bucket is still pending (14 objects). Try again when it finishes.',
      ),
    ).toBeVisible();
    expect(
      alert.getByText(
        "Ledger has no purge handler yet, so its data can't be proven deleted. Purge is not available for it yet.",
      ),
    ).toBeVisible();
    expect(screen.getByRole('dialog', { name: 'Purge Ledger?' })).toBeVisible();
  });

  it('says a plugin without a purge handler cannot be purged', async () => {
    server.use(
      http.post('/api/v1/plugins/:id\\:purge', () => conflict('plugin_purge_unsupported')),
    );
    const user = userEvent.setup();
    const dialog = within(await openPurge(user));
    await user.type(dialog.getByLabelText('Type ledger to confirm'), 'ledger');
    await user.click(dialog.getByRole('button', { name: 'Purge data' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(
      "Ledger has no purge handler yet, so its data can't be proven deleted. Purge is not available for it yet.",
    );
  });
});

describe('Admin › Plugins: a purge whose answer is not a refusal', () => {
  // Retry-After 0: the mutation's own retries (5xx) go out at once.
  const serverError = () =>
    HttpResponse.json(
      {
        type: 'https://wrapt.example/problems/internal',
        title: 'internal',
        status: 500,
        code: 'internal',
      },
      {
        status: 500,
        headers: { 'Content-Type': 'application/problem+json', 'Retry-After': '0' },
      },
    );
  async function purgeLedger(user: ReturnType<typeof userEvent.setup>) {
    await mount();
    const drawer = within(await openPlugin(user, 'ledger'));
    await user.click(drawer.getByRole('button', { name: 'Purge data…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Purge Ledger?' }));
    await user.type(dialog.getByLabelText('Type ledger to confirm'), 'ledger');
    await user.click(dialog.getByRole('button', { name: 'Purge data' }));
    return dialog;
  }

  it('does not claim nothing was purged when the server fails and the state is unknown', async () => {
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({ items: [view('ledger', 'Ledger', { state: 'maintenance' })] }),
      ),
      http.post('/api/v1/plugins/:id\\:purge', serverError),
    );
    const user = userEvent.setup();
    const dialog = await purgeLedger(user);
    const alert = within(await dialog.findByRole('alert'));
    expect(alert.getByText('We could not confirm the result.')).toBeVisible();
    expect(alert.getByText(/may have gone through/)).toBeVisible();
    expect(alert.queryByText('Nothing was purged.')).toBeNull();
  }, 15000);

  it('closes the dialog when the refreshed list shows the plugin purged', async () => {
    let state: 'maintenance' | 'purged' = 'maintenance';
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({ items: [view('ledger', 'Ledger', { state })] }),
      ),
      http.post('/api/v1/plugins/:id\\:purge', () => {
        // The purge committed; the answer is lost.
        state = 'purged';
        return serverError();
      }),
    );
    const user = userEvent.setup();
    await purgeLedger(user);
    await waitFor(
      () => {
        expect(screen.queryByRole('dialog', { name: 'Purge Ledger?' })).toBeNull();
      },
      { timeout: 10000 },
    );
    const row = within(await table())
      .getByText('ledger')
      .closest('tr');
    await waitFor(() => {
      expect(within(row as HTMLElement).getByText('Purged')).toBeVisible();
    });
  }, 15000);
});

describe('Admin › Plugins: no changes while offline or in read-only maintenance', () => {
  const restrictions: [string, () => void, string][] = [
    [
      'offline',
      () => {
        act(() => {
          onlineManager.setOnline(false);
        });
      },
      'Offline',
    ],
    [
      'read-only maintenance',
      () => {
        act(() => {
          maintenanceStore.getState().setMaintenance({ read_only: true });
        });
      },
      'Read-only maintenance',
    ],
  ];
  const plugins = () =>
    http.get('/api/v1/plugins', () =>
      HttpResponse.json({
        items: [
          view('tasks', 'Tasks'),
          view('survey-forms', 'Survey forms', { state: 'disabled', removable: true }),
          view('ledger', 'Ledger', { state: 'maintenance', removable: true }),
        ],
      }),
    );

  it.each(restrictions)('%s: the drawer actions are off', async (_n, restrict, label) => {
    server.use(plugins());
    const user = userEvent.setup();
    await mount();
    let drawer = within(await openPlugin(user, 'survey-forms'));
    expect(drawer.getByRole('button', { name: 'Enable' })).toBeEnabled();
    restrict();
    expect(drawer.getByRole('button', { name: 'Enable' })).toBeDisabled();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeDisabled();
    expect(drawer.getByText(`Changes are off: ${label}.`)).toBeVisible();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'Survey forms' })).toBeNull();
    });
    drawer = within(await openPlugin(user, 'ledger'));
    expect(drawer.getByRole('button', { name: 'Enable' })).toBeDisabled();
    expect(drawer.getByRole('button', { name: 'Purge data…' })).toBeDisabled();
    expect(count('POST', '/api/v1/plugins/survey-forms:enable')).toBe(0);
  });

  it.each(restrictions)('%s: an open confirmation cannot be confirmed', async (_n, restrict) => {
    server.use(plugins());
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'tasks')).getByRole('button', { name: 'Disable' }),
    );
    const dialog = within(await screen.findByRole('dialog', { name: 'Switch off Tasks?' }));
    expect(dialog.getByRole('button', { name: 'Disable' })).toBeEnabled();
    restrict();
    expect(dialog.getByRole('button', { name: 'Disable' })).toBeDisabled();
    await user.click(dialog.getByRole('button', { name: 'Disable' }));
    expect(count('POST', '/api/v1/plugins/tasks:disable')).toBe(0);
  });

  it.each(restrictions)('%s: the purge button stays off', async (_n, restrict) => {
    server.use(plugins());
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'ledger')).getByRole('button', { name: 'Purge data…' }),
    );
    const dialog = within(await screen.findByRole('dialog', { name: 'Purge Ledger?' }));
    await user.type(dialog.getByLabelText('Type ledger to confirm'), 'ledger');
    expect(dialog.getByRole('button', { name: 'Purge data' })).toBeEnabled();
    restrict();
    expect(dialog.getByRole('button', { name: 'Purge data' })).toBeDisabled();
    await user.type(dialog.getByLabelText('Type ledger to confirm'), '{Enter}');
    expect(count('POST', '/api/v1/plugins/ledger:purge')).toBe(0);
  });
});

describe('Admin › Plugins: access', () => {
  it('gives a member the no-access state and reads nothing', async () => {
    await renderShell('/admin/plugins', { role: 'member', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(screen.queryByRole('table', { name: 'Plugins' })).toBeNull();
    expect(count('GET', '/api/v1/plugins')).toBe(0);
  });

  it('lists Plugins first under the Plugins subheading, as Manage plugins (admin-menu-groups D1)', async () => {
    await renderShell('/admin/plugins', { role: 'admin', api: signed.api });
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    const plugins = within(nav).getByRole('list', { name: 'Plugins' });
    expect(within(plugins).getAllByRole('link')[0]).toHaveTextContent('Manage plugins');
    expect(within(nav).getByRole('link', { name: 'Manage plugins' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });
});

describe('Admin › Plugins: foundation plugins', () => {
  const directory = (over: Record<string, unknown> = {}) =>
    view('directory', 'Directory', { removable: true, foundation: true, ...over });
  const chainItems = () => [
    directory(),
    view('crm', 'CRM', { requires: ['directory'] }),
    view('campaigns', 'Campaigns', { requires: ['crm'] }),
    view('analytics', 'Analytics', { optional: ['directory'], removable: true }),
    view('loops', 'Loops', { core: true }),
  ];
  const serveList = (items: Record<string, unknown>[]) => {
    server.use(http.get('/api/v1/plugins', () => HttpResponse.json({ items })));
  };
  const bodyOf = async (path: string) => {
    await waitFor(() => {
      expect(count('POST', path)).toBe(1);
    });
    const raw = seen.find((r) => r.method === 'POST' && r.path === path)?.body ?? '';
    return raw === '' ? null : (JSON.parse(raw) as unknown);
  };

  it('tags a foundation in the list, next to Removable', async () => {
    serveList(chainItems());
    await mount();
    const row = within(await table())
      .getByText('directory')
      .closest('tr');
    expect(within(row as HTMLElement).getByText('Removable')).toBeVisible();
    expect(within(row as HTMLElement).getByText('Foundation')).toBeVisible();
    const crm = within(await table())
      .getByText('crm')
      .closest('tr');
    expect(within(crm as HTMLElement).queryByText('Foundation')).toBeNull();
  });

  it('lists in the drawer everything that needs it, and what uses it when installed', async () => {
    serveList(chainItems());
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'directory'));
    expect(drawer.getByText('Foundation plugin · module · native')).toBeVisible();
    const required = within(drawer.getByRole('region', { name: 'Required by' }));
    expect(required.getByText('CRM')).toBeVisible();
    expect(required.getByText('Campaigns')).toBeVisible();
    expect(required.getAllByText('Enabled')).toHaveLength(2);
    const uses = within(drawer.getByRole('region', { name: 'Uses it when installed' }));
    expect(uses.getByText('Analytics')).toBeVisible();
    expect(drawer.getByRole('button', { name: 'Disable' })).toBeEnabled();
    expect(drawer.getByRole('button', { name: 'Remove' })).toBeEnabled();
  });

  it('asks about the chain before Disable: lists both groups, and the box gates the button', async () => {
    serveList(chainItems());
    server.use(
      http.post('/api/v1/plugins/:id\\:disable', () =>
        HttpResponse.json(directory({ state: 'disabled' })),
      ),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'directory')).getByRole('button', { name: 'Disable' }),
    );
    const dialog = within(
      await screen.findByRole('dialog', {
        name: 'Switch off Directory and 2 plugins that need it?',
      }),
    );
    const together = within(dialog.getByRole('region', { name: 'Switched off together' }));
    expect(together.getByText('Directory')).toBeVisible();
    expect(together.getByText('CRM')).toBeVisible();
    expect(together.getByText('Campaigns')).toBeVisible();
    const less = within(dialog.getByRole('region', { name: 'Keep working with less' }));
    expect(less.getByText('Analytics')).toBeVisible();

    const go = dialog.getByRole('button', { name: 'Switch off 3 plugins' });
    expect(go).toBeDisabled();
    await user.click(dialog.getByRole('checkbox', { name: /I understand that 3 plugins stop/ }));
    expect(go).toBeEnabled();
    await user.click(go);
    expect(await bodyOf('/api/v1/plugins/directory:disable')).toEqual({
      cascade: { expected: ['crm', 'campaigns'] },
    });
    expect(
      await screen.findByText('Directory and 2 plugins are switched off. Their data is kept.'),
    ).toBeVisible();
  });

  it('asks the chain question again with the new list when it changed', async () => {
    serveList(chainItems());
    let answers = 0;
    server.use(
      http.post('/api/v1/plugins/:id\\:remove', () => {
        answers += 1;
        return answers === 1
          ? conflict('plugin_dependents_changed', { dependents: ['crm', 'campaigns', 'boards'] })
          : HttpResponse.json(directory({ state: 'maintenance' }));
      }),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'directory')).getByRole('button', { name: 'Remove' }),
    );
    const first = within(
      await screen.findByRole('dialog', {
        name: 'Remove Directory and switch off 2 plugins that need it?',
      }),
    );
    await user.click(first.getByRole('checkbox'));
    await user.click(first.getByRole('button', { name: 'Remove and switch off 3' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/directory:remove')).toBe(1);
    });

    const again = within(
      await screen.findByRole('dialog', {
        name: 'Remove Directory and switch off 3 plugins that need it?',
      }),
    );
    expect(again.getByRole('alert')).toHaveTextContent(
      'The plugins that need Directory changed while you were looking: CRM, Campaigns and boards.',
    );
    expect(again.getByRole('checkbox')).not.toBeChecked();
    expect(again.getByRole('button', { name: 'Remove and switch off 4' })).toBeDisabled();
    await user.click(again.getByRole('checkbox'));
    await user.click(again.getByRole('button', { name: 'Remove and switch off 4' }));
    await waitFor(() => {
      expect(count('POST', '/api/v1/plugins/directory:remove')).toBe(2);
    });
    const second = seen.filter((r) => r.path === '/api/v1/plugins/directory:remove')[1];
    expect(JSON.parse(second?.body ?? '')).toEqual({
      cascade: { expected: ['crm', 'campaigns', 'boards'] },
    });
  });

  it('gives a foundation nobody needs the plain confirmation, with no body', async () => {
    serveList([directory(), view('loops', 'Loops', { core: true })]);
    server.use(
      http.post('/api/v1/plugins/:id\\:disable', () =>
        HttpResponse.json(directory({ state: 'disabled' })),
      ),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'directory')).getByRole('button', { name: 'Disable' }),
    );
    await user.click(
      within(await screen.findByRole('dialog', { name: 'Switch off Directory?' })).getByRole(
        'button',
        { name: 'Disable' },
      ),
    );
    expect(await bodyOf('/api/v1/plugins/directory:disable')).toBeNull();
  });

  it('switches on what a plugin needs in the same step, and sends with_requirements', async () => {
    serveList([
      directory({ state: 'disabled' }),
      view('crm', 'CRM', { requires: ['directory'], state: 'disabled' }),
    ]);
    server.use(
      http.post('/api/v1/plugins/:id\\:enable', () => HttpResponse.json(view('crm', 'CRM'))),
    );
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'crm'));
    expect(drawer.getByRole('button', { name: 'Enable' })).toBeEnabled();
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'CRM needs Directory' }));
    expect(dialog.getByText('Directory is off. Switch both on?')).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Enable Directory and CRM' }));
    expect(await bodyOf('/api/v1/plugins/crm:enable')).toEqual({
      with_requirements: ['directory'],
    });
    expect(await screen.findByText('CRM is enabled')).toBeVisible();
  });

  it('shows the new set when what a plugin needs changed', async () => {
    serveList([
      directory({ state: 'disabled' }),
      view('crm', 'CRM', { requires: ['directory'], state: 'disabled' }),
    ]);
    server.use(
      http.post('/api/v1/plugins/:id\\:enable', () =>
        conflict('plugin_requirements_changed', { requires: ['directory', 'people'] }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(within(await openPlugin(user, 'crm')).getByRole('button', { name: 'Enable' }));
    await user.click(
      within(await screen.findByRole('dialog', { name: 'CRM needs Directory' })).getByRole(
        'button',
        { name: 'Enable Directory and CRM' },
      ),
    );
    const again = within(
      await screen.findByRole('dialog', { name: 'CRM needs Directory and people' }),
    );
    expect(again.getByRole('alert')).toHaveTextContent('It now needs Directory and people');
    expect(again.getByRole('button', { name: 'Enable Directory, people and CRM' })).toBeVisible();
  });

  it('offers to switch back on what a foundation took down, and sends restore', async () => {
    serveList([
      directory({ state: 'disabled' }),
      view('crm', 'CRM', {
        requires: ['directory'],
        state: 'disabled',
        cascade_from: 'directory',
      }),
      view('web', 'Web', {
        requires: ['directory', 'analytics'],
        state: 'disabled',
        cascade_from: 'directory',
      }),
      view('analytics', 'Analytics', { state: 'disabled', removable: true }),
    ]);
    server.use(http.post('/api/v1/plugins/:id\\:enable', () => HttpResponse.json(directory())));
    const user = userEvent.setup();
    await mount();
    const drawer = within(await openPlugin(user, 'directory'));
    expect(drawer.getByText('2 plugins were switched off with Directory.')).toBeVisible();
    await user.click(drawer.getByRole('button', { name: 'Enable' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Switch on Directory' }));
    expect(dialog.getByRole('checkbox', { name: 'CRM' })).toBeChecked();
    const web = dialog.getByRole('checkbox', { name: 'Web' });
    expect(web).toHaveAttribute('aria-disabled', 'true');
    expect(web).not.toBeChecked();
    expect(dialog.getByText('Needs Analytics, which is off')).toBeVisible();
    await user.click(dialog.getByRole('button', { name: 'Switch on Directory and 1 plugin' }));
    expect(await bodyOf('/api/v1/plugins/directory:enable')).toEqual({ restore: ['crm'] });
    expect(
      await screen.findByText('Directory is enabled, with 1 plugin switched back on'),
    ).toBeVisible();
  });

  it('unticking a plugin unticks and locks the ones that need it, and sends neither', async () => {
    serveList([
      directory({ state: 'disabled' }),
      view('crm', 'CRM', {
        requires: ['directory'],
        state: 'disabled',
        cascade_from: 'directory',
      }),
      view('campaigns', 'Campaigns', {
        requires: ['directory', 'crm'],
        state: 'disabled',
        cascade_from: 'directory',
      }),
    ]);
    server.use(http.post('/api/v1/plugins/:id\\:enable', () => HttpResponse.json(directory())));
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'directory')).getByRole('button', { name: 'Enable' }),
    );
    const dialog = within(await screen.findByRole('dialog', { name: 'Switch on Directory' }));
    const campaigns = dialog.getByRole('checkbox', { name: 'Campaigns' });
    expect(campaigns).toBeChecked();
    await user.click(dialog.getByRole('checkbox', { name: 'CRM' }));
    expect(campaigns).not.toBeChecked();
    expect(campaigns).toHaveAttribute('aria-disabled', 'true');
    expect(dialog.getByText('Needs CRM, which is off')).toBeVisible();
    await user.click(dialog.getByRole('checkbox', { name: 'CRM' }));
    expect(dialog.getByRole('checkbox', { name: 'Campaigns' })).toBeChecked();
    await user.click(dialog.getByRole('checkbox', { name: 'CRM' }));
    await user.click(dialog.getByRole('button', { name: 'Switch on Directory' }));
    expect(await bodyOf('/api/v1/plugins/directory:enable')).toBeNull();
  });

  it('shows a plugin whose requirement is blocked as unticked and locked from the start', async () => {
    serveList([
      directory({ state: 'disabled' }),
      view('crm', 'CRM', {
        requires: ['directory', 'analytics'],
        state: 'disabled',
        cascade_from: 'directory',
      }),
      view('campaigns', 'Campaigns', {
        requires: ['directory', 'crm'],
        state: 'disabled',
        cascade_from: 'directory',
      }),
      view('analytics', 'Analytics', { state: 'disabled', removable: true }),
    ]);
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'directory')).getByRole('button', { name: 'Enable' }),
    );
    const dialog = within(await screen.findByRole('dialog', { name: 'Switch on Directory' }));
    const campaigns = dialog.getByRole('checkbox', { name: 'Campaigns' });
    expect(campaigns).not.toBeChecked();
    expect(campaigns).toHaveAttribute('aria-disabled', 'true');
    expect(dialog.getByText('Needs CRM, which is off')).toBeVisible();
    expect(dialog.getByText('Needs Analytics, which is off')).toBeVisible();
    expect(dialog.getByRole('button', { name: 'Switch on Directory' })).toBeVisible();
  });

  it('sends no restore when the person unticks every plugin', async () => {
    serveList([
      directory({ state: 'disabled' }),
      view('crm', 'CRM', {
        requires: ['directory'],
        state: 'disabled',
        cascade_from: 'directory',
      }),
    ]);
    server.use(http.post('/api/v1/plugins/:id\\:enable', () => HttpResponse.json(directory())));
    const user = userEvent.setup();
    await mount();
    await user.click(
      within(await openPlugin(user, 'directory')).getByRole('button', { name: 'Enable' }),
    );
    const dialog = within(await screen.findByRole('dialog', { name: 'Switch on Directory' }));
    await user.click(dialog.getByRole('checkbox', { name: 'CRM' }));
    await user.click(dialog.getByRole('button', { name: 'Switch on Directory' }));
    expect(await bodyOf('/api/v1/plugins/directory:enable')).toBeNull();
  });
});

describe('Admin › Plugins: Purge counts', () => {
  const preview = (directory: unknown) =>
    http.get('/api/v1/plugins/ledger/purge-preview', () =>
      HttpResponse.json({ plugin: 'ledger', directory }),
    );
  const counts = (over: Record<string, unknown> = {}) => ({
    people_deleted: 1204,
    organizations_deleted: 288,
    people_kept: 96,
    organizations_kept: 24,
    kept_by: [
      { plugin: 'web-analytics', name: 'Web Analytics', people: 71, organizations: 0 },
      { plugin: 'meetings', name: 'Meetings', people: 20, organizations: 5 },
    ],
    ...over,
  });
  async function openPurge(user: ReturnType<typeof userEvent.setup>) {
    await mount();
    await user.click(await screen.findByRole('button', { name: 'Maintenance 1' }));
    const drawer = within(await openPlugin(user, 'ledger'));
    await user.click(drawer.getByRole('button', { name: 'Purge data…' }));
    return within(await screen.findByRole('dialog', { name: 'Purge Ledger?' }));
  }

  it('says how many people and organizations are deleted and which stay', async () => {
    server.use(preview(counts()));
    const dialog = await openPurge(userEvent.setup());
    expect(
      await dialog.findByText(
        '1,204 people and 288 organizations are deleted. 96 people and 24 organizations stay because other plugins know them: Web Analytics (71), Meetings (25).',
      ),
    ).toBeVisible();
  });

  it('leaves the "stay" sentence out when nothing stays, and says "1 person"', async () => {
    server.use(
      preview(
        counts({
          people_deleted: 1,
          organizations_deleted: 1,
          people_kept: 0,
          organizations_kept: 0,
          kept_by: [],
        }),
      ),
    );
    const dialog = await openPurge(userEvent.setup());
    expect(
      await dialog.findByText('1 person and 1 organization are deleted.', { exact: true }),
    ).toBeVisible();
  });

  it('names only the kept kind that is not zero', async () => {
    server.use(
      preview(
        counts({
          people_kept: 12,
          organizations_kept: 0,
          kept_by: [
            { plugin: 'web-analytics', name: 'Web Analytics', people: 12, organizations: 0 },
          ],
        }),
      ),
    );
    const dialog = await openPurge(userEvent.setup());
    expect(
      await dialog.findByText(
        / 12 people stay because other plugins know them: Web Analytics \(12\)\.$/,
      ),
    ).toBeVisible();
  });

  it('shows nothing extra when the Directory has nothing to say', async () => {
    server.use(preview(null));
    const dialog = await openPurge(userEvent.setup());
    await waitFor(() => {
      expect(seen.some((r) => r.path === '/api/v1/plugins/ledger/purge-preview')).toBe(true);
    });
    expect(dialog.queryByRole('note')).toBeNull();
    expect(dialog.queryByText(/are deleted\./)).toBeNull();
  });

  it('still lets the purge go through when the read fails', async () => {
    server.use(
      http.get('/api/v1/plugins/ledger/purge-preview', () =>
        HttpResponse.json({ title: 'x', status: 500 }, { status: 500 }),
      ),
    );
    const user = userEvent.setup();
    const dialog = await openPurge(user);
    await waitFor(() => {
      expect(seen.some((r) => r.path === '/api/v1/plugins/ledger/purge-preview')).toBe(true);
    });
    expect(dialog.queryByText(/are deleted\./)).toBeNull();
    await user.type(dialog.getByLabelText('Type ledger to confirm'), 'ledger');
    expect(dialog.getByRole('button', { name: 'Purge data' })).toBeEnabled();
  });

  it('shows what stays after a purge of the Directory itself', async () => {
    server.use(
      http.get('/api/v1/plugins', () =>
        HttpResponse.json({
          items: [view('directory', 'Directory', { state: 'maintenance', removable: true })],
        }),
      ),
    );
    const user = userEvent.setup();
    await mount();
    await user.click(await screen.findByRole('button', { name: 'Maintenance 1' }));
    const drawer = within(await openPlugin(user, 'directory'));
    await user.click(drawer.getByRole('button', { name: 'Purge data…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Purge Directory?' }));
    expect(dialog.getByText('What stays after a purge')).toBeVisible();
    expect(
      dialog.getByText(/Erasure records \(so erased people are never created again\)/),
    ).toBeVisible();
    expect(seen.some((r) => r.path.endsWith('purge-preview'))).toBe(false);
  });
});
