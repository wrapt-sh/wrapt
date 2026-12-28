import { onlineManager } from '@tanstack/react-query';
import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { defineModule } from '@/shell/sdk';
import { instanceView } from '@/shell/setup/fixtures';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';

const server = setupServer(...handlers);
const requests: { method: string; url: string; headers: Headers; body: string }[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    void request
      .clone()
      .text()
      .then((body) => {
        requests.push({ method: request.method, url: request.url, headers: request.headers, body });
      });
  });
});
afterAll(() => {
  server.close();
});

let signed: MockSignedIn;
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  signed = signInMock(0);
  requests.length = 0;
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

const writes = () => requests.filter((r) => r.method !== 'GET');

/** The Admin menu as `[group label, [link texts]]`, in order. */
function menu(nav: HTMLElement): [string, string[]][] {
  return within(nav)
    .getAllByRole('list')
    .map((list) => [
      document.getElementById(list.getAttribute('aria-labelledby') ?? '')?.textContent ?? '',
      within(list)
        .getAllByRole('link')
        .map((a) => a.textContent),
    ]);
}

/** Answers the instance view with single-user mode on or off (plan D4). */
function instanceAnswers(singleUser: boolean) {
  server.use(
    http.get('/api/v1/admin/instance', () =>
      HttpResponse.json(instanceView({ setup_state: 'complete', single_user: singleUser })),
    ),
  );
}

const TEAM_MENU: [string, string[]][] = [
  [
    'Workspace',
    ['Projects', 'Users', 'Sign-in', 'Grants', 'Integrations', 'Email delivery', 'Onboarding'],
  ],
  ['Plugins', ['Manage plugins']],
  ['System', ['Instance', 'System', 'Audit']],
];

async function chooseRole(user: ReturnType<typeof userEvent.setup>, person: string, role: string) {
  await user.click(await screen.findByRole('combobox', { name: `Role of ${person}` }));
  await user.click(await screen.findByRole('option', { name: role }));
}

describe('Admin routes and gate (SHL-FR-90)', () => {
  it('shows the no-access state to a member and a guest, and no section list', async () => {
    for (const role of ['member', 'guest'] as const) {
      const { unmount, router } = await renderShell('/admin', { role, api: signed.api });
      expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
      expect(screen.queryByRole('navigation', { name: 'Admin sections' })).toBeNull();
      expect(router.state.location.pathname).toBe('/admin');
      unmount();
    }
  });

  it('shows no-access on a section URL too, and sends no request for the users', async () => {
    await renderShell('/admin/users', { role: 'member', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(requests.filter((r) => r.url.includes('/admin/users'))).toHaveLength(0);
  });

  it('redirects /admin to /admin/projects for an admin and groups the sections under subheadings (plan D1)', async () => {
    instanceAnswers(false);
    const { router } = await renderShell('/admin', { role: 'admin', api: signed.api });
    expect(router.state.location.pathname).toBe('/admin/projects');
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    await waitFor(() => {
      expect(menu(nav)).toEqual(TEAM_MENU);
    });
    expect(within(nav).getByRole('link', { name: 'Manage plugins' })).toHaveAttribute(
      'href',
      '/admin/plugins',
    );
  });

  it('opens a shell section and shows not-found for an unknown one', async () => {
    const { unmount } = await renderShell('/admin/audit', { role: 'admin', api: signed.api });
    expect(await screen.findByRole('heading', { level: 2, name: 'Audit' })).toBeVisible();
    unmount();
    await renderShell('/admin/nope', { role: 'admin', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Section not found' })).toBeVisible();
  });

  it.each(['agents', 'privacy'])(
    'has no %s section any more: not found, and no link (plan D3)',
    async (id) => {
      await renderShell(`/admin/${id}`, { role: 'admin', api: signed.api });
      expect(await screen.findByRole('heading', { name: 'Section not found' })).toBeVisible();
      const nav = screen.getByRole('navigation', { name: 'Admin sections' });
      expect(within(nav).queryByRole('link', { name: /agents|privacy/i })).toBeNull();
    },
  );

  it('hides Users, Sign-in and Grants in single-user mode (plan D6)', async () => {
    instanceAnswers(true);
    await renderShell('/admin/projects', { role: 'admin', api: signed.api });
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    await waitFor(() => {
      expect(menu(nav)).toEqual([
        ['Workspace', ['Projects', 'Integrations', 'Email delivery', 'Onboarding']],
        ['Plugins', ['Manage plugins']],
        ['System', ['Instance', 'System', 'Audit']],
      ]);
    });
  });

  it.each(['users', 'signin', 'grants'])(
    'sends /admin/%s to Admin → Projects in single-user mode (plan D6)',
    async (id) => {
      instanceAnswers(true);
      const { router } = await renderShell(`/admin/${id}`, { role: 'admin', api: signed.api });
      await waitFor(() => {
        expect(router.state.location.pathname).toBe('/admin/projects');
      });
    },
  );

  it('keeps Users, Sign-in and Grants out while the instance view loads, and shows them when it fails (plan D6)', async () => {
    server.use(
      http.get('/api/v1/admin/instance', async () => {
        await delay('infinite');
        return HttpResponse.json({});
      }),
    );
    const pending = await renderShell('/admin/projects', { role: 'admin', api: signed.api });
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    expect(within(nav).getByRole('link', { name: 'Projects' })).toBeVisible();
    for (const name of ['Users', 'Sign-in', 'Grants']) {
      expect(within(nav).queryByRole('link', { name })).toBeNull();
    }
    pending.unmount();

    server.use(
      http.get('/api/v1/admin/instance', () =>
        HttpResponse.json({ type: 'about:blank', title: 'Boom', status: 500 }, { status: 500 }),
      ),
    );
    await renderShell('/admin/projects', { role: 'admin', api: signed.api });
    const failed = await screen.findByRole('navigation', { name: 'Admin sections' });
    await waitFor(() => {
      expect(menu(failed)).toEqual(TEAM_MENU);
    });
  });

  it('sends the removed Threads projects section to Admin → Projects (PJ5)', async () => {
    const { router } = await renderShell('/admin/threads.projects', {
      role: 'admin',
      api: signed.api,
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/projects');
    });
    expect(screen.queryByRole('heading', { name: 'Section not found' })).toBeNull();
  });

  it('sends /admin/runners to Admin → Runners and keeps the sign-in return parameters (OV4d)', async () => {
    const { router } = await renderShell(
      '/admin/runners?oauth=connected&provider=digitalocean&connection=019b0000-0000-7000-8000-0000000000c2',
      { role: 'admin', api: signed.api },
    );
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/admin/threads.runners');
    });
    expect(router.state.location.search).toMatchObject({
      oauth: 'connected',
      provider: 'digitalocean',
      connection: '019b0000-0000-7000-8000-0000000000c2',
    });
    // The Threads module is not registered in this world, so `threads.runners` has no page here;
    // the redirect itself is what this test proves (the Threads tests open the real section).
    expect(await screen.findByRole('heading', { name: 'Section not found' })).toBeVisible();
  });

  it('has no Costs section (SHL-FR-95)', async () => {
    await renderShell('/admin/costs', { role: 'admin', api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Section not found' })).toBeVisible();
    expect(
      within(screen.getByRole('navigation', { name: 'Admin sections' })).queryByRole('link', {
        name: 'Costs',
      }),
    ).toBeNull();
  });

  it('puts module sections in their group by order, after the shell sections; no group means Plugins (plan D1, D2)', async () => {
    instanceAnswers(false);
    const section = (id: string, title: string, order: number, group?: 'agents') => ({
      id,
      title,
      order,
      ...(group ? { group } : {}),
      Section: () => <p>{title} body</p>,
    });
    const threads = defineModule({
      id: 'threads',
      label: 'Threads',
      icon: 'threads',
      basePath: '/threads',
      nav: { placement: 'top', order: 40 },
      admin: [
        section('pool', 'Account pool', 30, 'agents'),
        section('settings', 'Threads', 10, 'agents'),
        section('skills', 'Skills', 25, 'agents'),
      ],
    });
    const loops = defineModule({
      id: 'loops',
      label: 'Loops',
      icon: 'loops',
      basePath: '/loops',
      nav: { placement: 'top', order: 50 },
      admin: [section('freeze', 'Loops', 60, 'agents')],
    });
    const crm = defineModule({
      id: 'crm',
      label: 'CRM',
      icon: 'crm',
      basePath: '/crm',
      nav: { placement: 'top', order: 60 },
      admin: [section('pricing', 'CRM', 66)],
    });
    await renderShell('/admin', {
      role: 'admin',
      api: signed.api,
      modules: [crm, threads, loops],
    });
    const nav = await screen.findByRole('navigation', { name: 'Admin sections' });
    await waitFor(() => {
      expect(menu(nav)).toEqual([
        TEAM_MENU[0],
        ['Agents', ['Threads', 'Skills', 'Account pool', 'Loops']],
        ['Plugins', ['Manage plugins', 'CRM']],
        TEAM_MENU[2],
      ]);
    });
    expect(within(nav).getByRole('link', { name: 'Threads' })).toHaveAttribute(
      'href',
      '/admin/threads.settings',
    );
    expect(within(nav).getByRole('link', { name: 'CRM' })).toHaveAttribute(
      'href',
      '/admin/crm.pricing',
    );
  });

  it('lists and mounts the admin sections of modules', async () => {
    const tasks = defineModule({
      id: 'tasks',
      label: 'Tasks',
      icon: 'tasks',
      basePath: '/tasks',
      nav: { placement: 'top', order: 20 },
      admin: [
        { id: 'workflow', title: 'Workflow', order: 1, Section: () => <p>Workflow rules</p> },
      ],
    });
    await renderShell('/admin/tasks.workflow', {
      role: 'admin',
      api: signed.api,
      modules: [tasks],
    });
    expect(await screen.findByText('Workflow rules')).toBeVisible();
    expect(
      within(screen.getByRole('navigation', { name: 'Admin sections' })).getByRole('link', {
        name: 'Workflow',
      }),
    ).toHaveAttribute('href', '/admin/tasks.workflow');
  });
});

describe('Admin › Users', () => {
  it('lists person, role, last active, onboarding and actions; a non-active status is a pill by the name', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    const table = await screen.findByRole('table', { name: 'Users' });
    for (const header of ['Person', 'Role', 'Last active', 'Onboarding', 'Actions']) {
      expect(within(table).getByRole('columnheader', { name: header })).toBeVisible();
    }
    for (const gone of ['Name', 'Email', 'Status']) {
      expect(within(table).queryByRole('columnheader', { name: gone })).toBeNull();
    }
    const tom = within(table).getByRole('row', { name: /Tom Becker/ });
    expect(within(tom).getByText('tom@wrapt.example')).toBeVisible();
    expect(within(tom).getByRole('combobox', { name: 'Role of Tom Becker' })).toHaveTextContent(
      'Member',
    );
    expect(within(tom).queryByText('Active')).toBeNull();
    const lena = within(table).getByRole('row', { name: /Lena Vogel/ });
    expect(within(lena).getByText('Deactivated')).toBeVisible();
  });

  it('changes a role: pending state while saving, then the row shows the answer and the list is read again', async () => {
    const user = userEvent.setup();
    let release: (() => void) | undefined;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.patch('/api/v1/admin/users/:id', async ({ params, request }) => {
        await gate;
        const body = (await request.json()) as { role: 'admin' | 'member' | 'guest' };
        const target = mockState.users.find((u) => u.id === params['id']);
        if (!target) return new HttpResponse(null, { status: 404 });
        const updated = { ...target, role: body.role };
        mockState.users = mockState.users.map((u) => (u.id === target.id ? updated : u));
        return HttpResponse.json(updated);
      }),
    );
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    await chooseRole(user, 'Tom Becker', 'Admin');
    const select = await screen.findByRole('combobox', { name: 'Role of Tom Becker' });
    // Not optimistic: still Member, busy and disabled while the request is out.
    await waitFor(() => {
      expect(select).toHaveAttribute('aria-busy', 'true');
    });
    expect(select).toHaveTextContent('Member');
    expect(screen.getByText('Saving…')).toBeVisible();
    release?.();
    await waitFor(() => {
      expect(screen.getByRole('combobox', { name: 'Role of Tom Becker' })).toHaveTextContent(
        'Admin',
      );
    });
    expect(screen.queryByText('Saving…')).toBeNull();
    const [sent] = writes();
    expect(sent?.method).toBe('PATCH');
    expect(sent?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    expect(sent?.headers.get('X-CSRF-Token')).toBe(signed.csrf);
    expect(sent?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(JSON.parse(sent?.body ?? '{}')).toEqual({ role: 'admin' });
    // The list was invalidated and fetched again after the write.
    await waitFor(() => {
      expect(
        requests.filter(
          (r) => r.method === 'GET' && new URL(r.url).pathname.endsWith('/admin/users'),
        ),
      ).toHaveLength(2);
    });
  });

  it('a failed change leaves the row as it was and says why', async () => {
    server.use(
      http.patch('/api/v1/admin/users/:id', () => new HttpResponse(null, { status: 403 })),
    );
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    await chooseRole(user, 'Tom Becker', 'Guest');
    expect(await screen.findByRole('alert')).toHaveTextContent("You can't change the role.");
    expect(screen.getByRole('combobox', { name: 'Role of Tom Becker' })).toHaveTextContent(
      'Member',
    );
    expect(mockState.users.find((u) => u.display_name === 'Tom Becker')?.role).toBe('member');
  });

  it('step_up_required shows "Confirm it\'s you" with the login link back to this section', async () => {
    mockState.stepUpRequired = true;
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    await chooseRole(user, 'Tom Becker', 'Admin');
    const prompt = await screen.findByRole('alert');
    expect(within(prompt).getByText("Confirm it's you")).toBeVisible();
    expect(within(prompt).getByRole('link', { name: 'Sign in again' })).toHaveAttribute(
      'href',
      `/auth/login?step_up=1&return=${encodeURIComponent('/admin/users')}`,
    );
    expect(screen.getByRole('combobox', { name: 'Role of Tom Becker' })).toHaveTextContent(
      'Member',
    );
  });

  it('the last-admin conflict is shown as a message and the role stays', async () => {
    const user = userEvent.setup();
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    await chooseRole(user, 'Maya Lind', 'Member');
    expect(await screen.findByRole('alert')).toHaveTextContent(
      "You can't remove the last admin. Make someone else an admin first.",
    );
    expect(screen.getByRole('combobox', { name: 'Role of Maya Lind' })).toHaveTextContent('Admin');
  });

  it('offline: the role selects are disabled and nothing is sent', async () => {
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    await screen.findByRole('table', { name: 'Users' });
    onlineManager.setOnline(false);
    await waitFor(() => {
      for (const select of screen.getAllByRole('combobox')) expect(select).toBeDisabled();
    });
    expect(screen.getByText('Offline: changes are disabled until it is over.')).toBeVisible();
    expect(writes()).toHaveLength(0);
  });

  it('shows an error with Retry when the list fails (a member-level 403 from the server)', async () => {
    server.use(http.get('/api/v1/admin/users', () => new HttpResponse(null, { status: 403 })));
    await renderShell('/admin/users', { role: 'admin', api: signed.api });
    expect(await screen.findByText("Couldn't load users")).toBeVisible();
    expect(screen.getByRole('button', { name: 'Retry' })).toBeVisible();
  });
});
