import { onlineManager } from '@tanstack/react-query';
import { configure, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { setDataLayer } from '@/data/current';
import { handlers } from '@/mocks/handlers';
import { MOCK_USERS } from '@/mocks/fixtures';
import {
  mockProjectsBootstrap,
  openMockModuleSetup,
  resetMockProjects,
  seedMockupProjects,
  setIsolation,
} from '@/mocks/projects';
import { resetMockPlugins, setMockPluginState } from '@/mocks/plugins';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { mockRunners, seedRunnerStates } from '@/mocks/runners';
import { mockGithubRepos, mockThreads, resetMockThreads } from '@/mocks/threads';
import { FIXTURE_PROJECTS, uuid } from '@/mocks/threads-fixtures';
import type { AdminUser } from '@wrapt/api-client/platform';
import { mockBootstrap } from '@/shell/mocks/user';
import type { ModuleManifest, Role } from '@/shell/sdk';
import { fixtureModules } from '@/test/fixtures/modules';
import { renderShell, signInMock, type MockSignedIn } from '@/shell/states/test-harness';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { getProjectsState, initProjects, lastProjectKey, resetProjects } from '../store';

// The first test loads the lazy Projects route; under CI load that passes the default 1 s.
configure({ asyncUtilTimeout: 5000 });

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
  resetMockProjects();
  seedMockupProjects();
  resetMockThreads();
  requests.length = 0;
});
afterEach(() => {
  server.resetHandlers();
  endMockSession();
  resetProjects();
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  setDataLayer(undefined);
});

/** The fixtures' modules; the CRM has a setup, as in the app. */
const MODULES: ModuleManifest[] = fixtureModules.map((m) =>
  m.id === 'crm' ? { ...m, setup: { asks: 'project_admin', Setup: () => null } } : m,
);

const MAYA = 0;
const INES = 3;
const OMAR = 4;

/** The mock server's id of a person of `MOCK_USERS`. */
const idOf = (index: number): string => MOCK_USERS[index]?.user.id ?? '';

/** Opens Admin → Projects as a mock person: a workspace admin, or a member with project roles. */
async function openProjects(index = MAYA, role: Role = 'admin', isolation = false) {
  signed = signInMock(index);
  // The project store holds the person's projects with their roles, as the boot step fills it.
  const projects = mockProjectsBootstrap(signed.userId, role).projects;
  initProjects({ ...mockBootstrap, isolation, projects });
  return renderShell('/admin/projects', {
    role,
    userId: signed.userId,
    api: signed.api,
    modules: MODULES,
  });
}

const writes = () => requests.filter((r) => r.method !== 'GET');
const sent = (method: string, part: string) =>
  requests.filter((r) => r.method === method && r.url.includes(part));
const bodyOf = (r: { body: string } | undefined): unknown =>
  r === undefined || r.body === '' ? undefined : JSON.parse(r.body);

async function openProject(user: ReturnType<typeof userEvent.setup>, name: string) {
  await user.click(await screen.findByRole('button', { name: `Open ${name}` }));
  return screen.findByRole('heading', { level: 3, name });
}

async function openTab(user: ReturnType<typeof userEvent.setup>, tab: string) {
  const nav = await screen.findByRole('navigation', { name: 'Project sections' });
  await user.click(within(nav).getByRole('button', { name: tab }));
}

describe('Admin → Projects: the list', () => {
  it('lists project, modules, members, repos and status, with no currency or open-threads column', async () => {
    await openProjects();
    const table = await screen.findByRole('table', { name: 'Projects' });
    expect(
      within(table)
        .getAllByRole('columnheader')
        .map((h) => h.textContent),
    ).toEqual(['Project', 'Modules', 'Members', 'Repos', 'Status', 'Actions']);
    expect(within(table).queryByRole('columnheader', { name: /Open threads/ })).toBeNull();

    const halcyon = await within(table).findByRole('row', { name: /\/halcyon/ });
    const cells = within(halcyon).getAllByRole('cell');
    expect(cells[0]).toHaveTextContent('Halcyon');
    expect(cells[0]).toHaveTextContent('/halcyon');
    expect(cells[0]).toHaveTextContent('Revenue operations for finance teams');
    expect(cells[1]).toHaveTextContent('6 of 12');
    await waitFor(() => {
      expect(cells[2]).toHaveTextContent('4');
      expect(cells[3]).toHaveTextContent('1');
    });
    expect(cells[4]).toHaveTextContent('Active');
    expect(halcyon).not.toHaveTextContent('EUR');

    const def = within(table).getByRole('row', { name: /\/default/ });
    expect(within(def).getAllByRole('cell')[1]).toHaveTextContent('12 of 12');
    await waitFor(() => {
      expect(within(def).getAllByRole('cell')[2]).toHaveTextContent('6');
      expect(within(def).getAllByRole('cell')[3]).toHaveTextContent('3');
    });

    const orchard = within(table).getByRole('row', { name: /\/orchard/ });
    expect(within(orchard).getAllByRole('cell')[4]).toHaveTextContent('Archived');
    // Fernhill has no repos: a dash, not a zero.
    const fernhill = within(table).getByRole('row', { name: /\/fernhill/ });
    await waitFor(() => {
      expect(within(fernhill).getAllByRole('cell')[3]).toHaveTextContent('–');
    });
  });

  it('says a workspace admin who is not in a project is not a member of it', async () => {
    await openProjects();
    const table = await screen.findByRole('table', { name: 'Projects' });
    const fernhill = within(table).getByRole('row', { name: /\/fernhill/ });
    await waitFor(() => {
      expect(fernhill).toHaveTextContent('(you: workspace admin)');
    });
    expect(within(table).getByRole('row', { name: /\/default/ })).not.toHaveTextContent(
      '(you: workspace admin)',
    );
  });

  it('opens a project with its five tabs and goes back to the list', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    const nav = screen.getByRole('navigation', { name: 'Project sections' });
    expect(
      within(nav)
        .getAllByRole('button')
        .map((b) => b.textContent),
    ).toEqual(['General', 'Modules', 'Members', 'Repos', 'Integrations']);
    expect(within(nav).getByRole('button', { name: 'General' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    await user.click(screen.getByRole('button', { name: 'All projects' }));
    expect(await screen.findByRole('table', { name: 'Projects' })).toBeVisible();
  });

  it('switches to the project from its page, archived ones included, and remembers it', async () => {
    const user = userEvent.setup();
    const { router } = await openProjects();
    // The spy does not navigate, so the admin page stays for the second switch.
    const push = vi.spyOn(router.history, 'push').mockImplementation(() => undefined);
    await openProject(user, 'Halcyon');
    await user.click(screen.getByRole('button', { name: 'Switch to this project' }));
    expect(push).toHaveBeenCalledWith('/halcyon');
    expect(localStorage.getItem(lastProjectKey(getProjectsState().userId ?? signed.userId))).toBe(
      'halcyon',
    );

    await user.click(screen.getByRole('button', { name: 'All projects' }));
    await openProject(user, 'Orchard');
    await user.click(screen.getByRole('button', { name: 'Switch to this project' }));
    expect(push).toHaveBeenCalledWith('/orchard');
  });

  it('shows names, never ids, on the Members tab', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Members');
    await screen.findByRole('combobox', { name: 'Role of Omar Haddad' });
    expect(document.body.textContent).not.toMatch(/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-/);
  });
});

describe('Admin → Projects: General', () => {
  it('saves name and description with If-Match from the version, an Idempotency-Key, and refreshes the bootstrap', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    const name = await screen.findByRole('textbox', { name: 'Name' });
    expect(screen.getByRole('button', { name: 'Save changes' })).toBeDisabled();
    await user.clear(name);
    await user.type(name, 'Halcyon Finance');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    expect(await screen.findByRole('heading', { level: 3, name: 'Halcyon Finance' })).toBeVisible();

    const patch = sent('PATCH', '/api/v1/projects/halcyon')[0];
    expect(patch?.headers.get('if-match')).toBe('"1"');
    expect(patch?.headers.get('idempotency-key')).toBeTruthy();
    expect(bodyOf(patch)).toEqual({ name: 'Halcyon Finance' });
    await waitFor(() => {
      expect(sent('GET', '/api/v1/bootstrap').length).toBeGreaterThan(0);
    });
  });

  it('sends the new version after a second save', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    const description = await screen.findByRole('textbox', { name: 'Description' });
    await user.clear(description);
    await user.type(description, 'First');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(sent('PATCH', '/api/v1/projects/halcyon')).toHaveLength(1);
    });
    // The page remounts the tab when the server's version changes: the old field goes away.
    await waitFor(() => {
      expect(description.isConnected).toBe(false);
    });
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Description' })).toHaveValue('First');
    });
    const again = screen.getByRole('textbox', { name: 'Description' });
    await user.clear(again);
    await user.type(again, 'Second');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    await waitFor(() => {
      expect(sent('PATCH', '/api/v1/projects/halcyon')).toHaveLength(2);
    });
    expect(sent('PATCH', '/api/v1/projects/halcyon')[1]?.headers.get('if-match')).toBe('"2"');
  });

  it.each([
    ['1bad', /2 to 40 lowercase letters/],
    ['crm', /reserved/],
    ['tasks', /reserved/],
    ['admin', /reserved/],
  ])('refuses the address %s before sending', async (address, message) => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    const field = await screen.findByRole('textbox', { name: 'Address' });
    await user.clear(field);
    await user.type(field, address);
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(message);
    expect(sent('PATCH', '/api/v1/projects/halcyon')).toHaveLength(0);
  });

  it('renames the address: the page follows the project', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    const field = await screen.findByRole('textbox', { name: 'Address' });
    await user.clear(field);
    await user.type(field, 'halcyon-fin');
    await user.click(screen.getByRole('button', { name: 'Save changes' }));
    expect(await screen.findByText('/halcyon-fin')).toBeVisible();
    expect(bodyOf(sent('PATCH', '/api/v1/projects/halcyon')[0])).toEqual({ slug: 'halcyon-fin' });
  });

  it('has no currency on the General tab: it is set in Admin → CRM', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    expect(await screen.findByRole('textbox', { name: 'Name' })).toBeVisible();
    expect(screen.queryByRole('combobox', { name: 'Currency' })).toBeNull();
    expect(screen.queryByText('Currency')).toBeNull();
  });

  it('archives and restores as a workspace admin, and refreshes the bootstrap', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Fernhill');
    await user.click(await screen.findByRole('button', { name: 'Archive' }));
    expect(await screen.findByRole('button', { name: 'Restore' })).toBeVisible();
    expect(screen.getAllByText('Archived').length).toBeGreaterThan(0);
    expect(sent('POST', '/api/v1/projects/fernhill:archive')).toHaveLength(1);
    expect(screen.getByRole('textbox', { name: 'Name' })).toBeDisabled();
    await user.click(screen.getByRole('button', { name: 'Restore' }));
    expect(await screen.findByRole('button', { name: 'Archive' })).toBeVisible();
    expect(sent('POST', '/api/v1/projects/fernhill:restore')).toHaveLength(1);
    await waitFor(() => {
      expect(sent('GET', '/api/v1/bootstrap').length).toBeGreaterThan(0);
    });
  });

  it('restores an archived project from the list', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Orchard');
    await user.click(await screen.findByRole('button', { name: 'Restore' }));
    expect(await screen.findByRole('button', { name: 'Archive' })).toBeVisible();
  });
});

describe('Admin → Projects: Modules', () => {
  it('turns a module on and off through :enable and :disable and refreshes the bootstrap', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Modules');
    const meetings = await screen.findByRole('switch', { name: 'Meetings' });
    expect(meetings).not.toBeChecked();
    expect(screen.getByRole('switch', { name: 'Tasks' })).toBeChecked();
    expect(screen.getByText(/6 of 12 on/)).toBeVisible();

    await user.click(meetings);
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Meetings' })).toBeChecked();
    });
    expect(sent('POST', '/api/v1/projects/halcyon/modules/meetings:enable')).toHaveLength(1);
    expect(screen.getByText(/7 of 12 on/)).toBeVisible();

    // The switches stay disabled until the first write has refreshed the reads.
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Tasks' })).not.toHaveAttribute('data-disabled');
    });
    await user.click(screen.getByRole('switch', { name: 'Tasks' }));
    await waitFor(() => {
      expect(screen.getByRole('switch', { name: 'Tasks' })).not.toBeChecked();
    });
    expect(sent('POST', '/api/v1/projects/halcyon/modules/tasks:disable')).toHaveLength(1);
    await waitFor(() => {
      expect(sent('GET', '/api/v1/bootstrap').length).toBeGreaterThan(0);
    });
  });

  it('opens the setup of a module, for the first time and again', async () => {
    openMockModuleSetup('crm');
    const user = userEvent.setup();
    const { router } = await openProjects(MAYA, 'admin', true);
    await openProject(user, 'Halcyon');
    await openTab(user, 'Modules');
    await user.click(await screen.findByRole('button', { name: 'CRM: Set up' }));
    await waitFor(() => {
      expect(router.state.location.publicHref).toBe('/halcyon/crm?setup=1');
    });
  });

  it('says that a setup was done before, and offers none for a module that is off', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Modules');
    expect(await screen.findByRole('button', { name: 'CRM: Set up again' })).toBeVisible();
    // A module without a setup has no button.
    expect(screen.queryByRole('button', { name: /^Tasks: / })).toBeNull();
    await user.click(screen.getByRole('switch', { name: 'CRM' }));
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: /^CRM: Set up/ })).toBeNull();
    });
  });

  it('shows a refusal of the server inline and keeps the switch where it was', async () => {
    server.use(
      http.post('/api/v1/projects/:slug/modules/:module\\:enable', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/validation_failed',
            title: 'This module cannot be switched',
            status: 422,
            code: 'project.module_not_switchable',
          },
          { status: 422, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Modules');
    await user.click(await screen.findByRole('switch', { name: 'Meetings' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('This module cannot be switched');
    expect(screen.getByRole('switch', { name: 'Meetings' })).not.toBeChecked();
  });
});

describe('Admin → Projects: Members', () => {
  it('changes a role through PATCH', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Members');
    const role = await screen.findByRole('combobox', { name: 'Role of Priya Rao' });
    expect(role).toHaveValue('member');
    await user.selectOptions(role, 'admin');
    await waitFor(() => {
      expect(screen.getByRole('combobox', { name: 'Role of Priya Rao' })).toHaveValue('admin');
    });
    const call = sent('PATCH', `/api/v1/projects/halcyon/members/${idOf(7)}`);
    expect(bodyOf(call[0])).toEqual({ role: 'admin' });
  });

  it('removes a member', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Members');
    await user.click(await screen.findByRole('button', { name: 'Remove Priya Rao' }));
    await waitFor(() => {
      expect(screen.queryByRole('button', { name: 'Remove Priya Rao' })).toBeNull();
    });
    expect(sent('DELETE', `/api/v1/projects/halcyon/members/${idOf(7)}`)).toHaveLength(1);
  });

  it('shows the server refusal to demote or remove the last admin', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Members');
    await user.selectOptions(
      await screen.findByRole('combobox', { name: 'Role of Omar Haddad' }),
      'member',
    );
    expect(await screen.findByRole('alert')).toHaveTextContent(/at least one admin/);
    expect(screen.getByRole('combobox', { name: 'Role of Omar Haddad' })).toHaveValue('admin');
    await user.click(screen.getByRole('button', { name: 'Remove Omar Haddad' }));
    await waitFor(() => {
      expect(screen.getAllByRole('alert')[0]).toHaveTextContent(/at least one admin/);
    });
    expect(screen.getByRole('button', { name: 'Remove Omar Haddad' })).toBeVisible();
  });

  it('adds a person from the directory', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Members');
    await user.click(await screen.findByRole('combobox', { name: 'Add a person' }));
    await user.click(await screen.findByRole('option', { name: /Tom Becker/ }));
    await user.click(screen.getByRole('button', { name: 'Add to project' }));
    expect(await screen.findByRole('combobox', { name: 'Role of Tom Becker' })).toHaveValue(
      'member',
    );
    expect(bodyOf(sent('POST', '/api/v1/projects/halcyon/members')[0])).toEqual({
      user_id: idOf(1),
      role: 'member',
    });
  });
});

describe('Admin → Projects: Repos', () => {
  it('lists the repos with their base branch and the skills of the project', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    expect(await screen.findByText('acme/halcyon')).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Base branch of acme/halcyon' })).toHaveValue(
      'main',
    );
    const skills = await screen.findByRole('list', { name: 'Library skills' });
    expect(within(skills).getByText('release-notes')).toBeVisible();
    expect(screen.getByText('Built-in skills: included')).toBeVisible();
    expect(screen.getByRole('button', { name: 'Edit skills' })).toBeEnabled();
    expect(sent('GET', '/api/v1/threads/skillsets/halcyon')).toHaveLength(1);
  });

  it('shows the skills read-only to a person who cannot edit the project', async () => {
    const user = userEvent.setup();
    await openProjects(OMAR, 'member');
    await openProject(user, 'Default');
    await openTab(user, 'Repos');
    const skills = await screen.findByRole('list', { name: 'Library skills' });
    expect(within(skills).getByText('release-notes')).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Edit skills' })).toBeNull();
  });

  it('saves the skills in order with If-Match from the skillset version', async () => {
    const user = userEvent.setup();
    const idOf = (name: string) =>
      [...mockThreads.skills.values()].find((k) => k.name === name)?.id;
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    await user.click(await screen.findByRole('button', { name: 'Edit skills' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: /Skills for threads in Halcyon/ }),
    );
    expect(await dialog.findByRole('checkbox', { name: 'release-notes' })).toBeChecked();
    await user.click(dialog.getByRole('checkbox', { name: 'pr-checklist' }));
    await user.click(dialog.getByRole('checkbox', { name: 'List built-in skills on the thread' }));
    await user.click(dialog.getByRole('button', { name: 'Save skills' }));
    await waitFor(() => {
      expect(sent('PATCH', '/api/v1/threads/skillsets/halcyon')).toHaveLength(1);
    });
    const request = sent('PATCH', '/api/v1/threads/skillsets/halcyon')[0];
    expect(request?.headers.get('if-match')).toBe('"1"');
    expect(bodyOf(request)).toEqual({
      skills: [idOf('release-notes'), idOf('pr-checklist')],
      include_builtins: false,
    });
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    const skills = await screen.findByRole('list', { name: 'Library skills' });
    expect(
      within(skills)
        .getAllByRole('listitem')
        .map((li) => li.textContent),
    ).toEqual(['release-notes', 'pr-checklist']);
    expect(await screen.findByText('Built-in skills: not included')).toBeVisible();
  });

  it('says the skills changed on a 412 and offers a reload', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    await user.click(await screen.findByRole('button', { name: 'Edit skills' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: /Skills for threads in Halcyon/ }),
    );
    await dialog.findByRole('checkbox', { name: 'release-notes' });
    // Someone else saved first.
    const website = mockThreads.projects.get(FIXTURE_PROJECTS[1]?.id ?? '');
    if (website) website.version += 1;
    await user.click(dialog.getByRole('checkbox', { name: 'pr-checklist' }));
    await user.click(dialog.getByRole('button', { name: 'Save skills' }));
    expect(await dialog.findByRole('alert')).toHaveTextContent(/skills changed since you opened/);
    expect(dialog.getByRole('button', { name: 'Save skills' })).toBeDisabled();
    await user.click(dialog.getByRole('button', { name: 'Reload skills' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(sent('PATCH', '/api/v1/threads/skillsets/halcyon')).toHaveLength(1);
    expect(await screen.findByRole('button', { name: 'Edit skills' })).toBeEnabled();
  });

  it('turns read-only when the server answers 403 to the skills save', async () => {
    server.use(
      http.patch('/api/v1/threads/skillsets/:project', () =>
        HttpResponse.json(
          { type: 'about:blank', title: 'Forbidden', status: 403, code: 'forbidden' },
          { status: 403, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    await user.click(await screen.findByRole('button', { name: 'Edit skills' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: /Skills for threads in Halcyon/ }),
    );
    await user.click(await dialog.findByRole('checkbox', { name: 'pr-checklist' }));
    await user.click(dialog.getByRole('button', { name: 'Save skills' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(await screen.findByText(/You can see these skills but not change them/)).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Edit skills' })).toBeNull();
  });

  it('marks the repos the project already binds in the picker and fills the entry from a pick', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    const picker = await screen.findByRole('combobox', { name: 'Pick a repo from the allow-list' });
    expect(
      within(picker).getByRole('option', { name: 'acme/halcyon (bound, main)' }),
    ).toBeDisabled();
    expect(within(picker).getByRole('option', { name: 'acme/halcyon-docs' })).toBeEnabled();
    expect(sent('GET', '/api/v1/threads/repos/available?project=halcyon')).toHaveLength(1);
    // No GitHub connection: the allow-list as before, with no search box and no GitHub panel.
    expect(screen.queryByRole('textbox', { name: 'Search repositories' })).toBeNull();
    expect(screen.queryByRole('table', { name: 'Repositories on GitHub' })).toBeNull();
    await user.selectOptions(picker, 'acme/halcyon-docs');
    expect(screen.getByRole('textbox', { name: 'Repository (owner/name)' })).toHaveValue(
      'acme/halcyon-docs',
    );
    await user.click(screen.getByRole('button', { name: 'Add repo' }));
    expect(await screen.findByText('acme/halcyon-docs')).toBeVisible();
    expect(bodyOf(sent('POST', '/api/v1/projects/halcyon/resources')[0])).toEqual({
      kind: 'github_repo',
      external_id: 'acme/halcyon-docs',
      config: { base_branch: 'main' },
    });
  });

  describe('with the GitHub connection', () => {
    const connection = uuid('c300', 1);
    /** Sixty repositories, so the list has a second page of 50. */
    const manyRepos = () =>
      Array.from({ length: 60 }, (_, i) => ({
        repo: `acme-example/repo-${String(i + 10)}`,
        private: i % 2 === 0,
        default_branch: 'main',
      }));
    const githubTable = () => screen.findByRole('table', { name: 'Repositories on GitHub' });

    it('lists the repositories in pages with their visibility and default branch, and Load more appends', async () => {
      mockGithubRepos.push(...manyRepos());
      const user = userEvent.setup();
      await openProjects();
      await openProject(user, 'Halcyon');
      await openTab(user, 'Repos');
      const table = within(await githubTable());
      expect(table.getAllByRole('row')).toHaveLength(50);
      const first = table.getByRole('row', { name: /acme-example\/repo-10/ });
      expect(first).toHaveTextContent('Private');
      expect(first).toHaveTextContent('main');
      expect(table.getByRole('row', { name: /acme-example\/repo-11/ })).toHaveTextContent('Public');
      expect(screen.getByText(/From your GitHub connection/)).toBeVisible();
      expect(
        screen.queryByRole('combobox', { name: 'Pick a repo from the allow-list' }),
      ).toBeNull();
      await user.click(screen.getByRole('button', { name: 'Load more' }));
      await waitFor(() => {
        // The 50 first, the 10 left, and the 8 allow-list repos the installation lacks.
        expect(table.getAllByRole('row')).toHaveLength(68);
      });
      expect(screen.queryByRole('button', { name: 'Load more' })).toBeNull();
      const asked = sent('GET', '/api/v1/threads/repos/available');
      expect(asked).toHaveLength(2);
      expect(asked[1]?.url).toContain('cursor=');
    });

    it('narrows the list by the search text', async () => {
      mockGithubRepos.push(...manyRepos());
      const user = userEvent.setup();
      await openProjects();
      await openProject(user, 'Halcyon');
      await openTab(user, 'Repos');
      const table = within(await githubTable());
      await user.type(screen.getByRole('textbox', { name: 'Search repositories' }), 'repo-69');
      await waitFor(() => {
        expect(table.getAllByRole('row')).toHaveLength(1);
      });
      expect(table.getByRole('row')).toHaveTextContent('acme-example/repo-69');
      expect(sent('GET', 'q=repo-69')).toHaveLength(1);
    });

    it('binds a switched-on repository through the connection with its default branch', async () => {
      mockGithubRepos.push({ repo: 'acme-example/aaa', private: true, default_branch: 'trunk' });
      const user = userEvent.setup();
      await openProjects();
      await openProject(user, 'Halcyon');
      await openTab(user, 'Repos');
      await user.click(await screen.findByRole('switch', { name: 'acme-example/aaa' }));
      expect(
        await screen.findByRole('textbox', { name: 'Base branch of acme-example/aaa' }),
      ).toHaveValue('trunk');
      expect(bodyOf(sent('POST', '/api/v1/projects/halcyon/resources')[0])).toEqual({
        kind: 'github_repo',
        external_id: 'acme-example/aaa',
        connection_id: connection,
        config: { base_branch: 'trunk' },
      });
    });

    it('shows a repository bound under another spelling as on, and removes it by its binding', async () => {
      mockGithubRepos.push({ repo: 'Acme/Halcyon', private: true, default_branch: 'main' });
      const user = userEvent.setup();
      await openProjects();
      await openProject(user, 'Halcyon');
      await openTab(user, 'Repos');
      const toggle = await screen.findByRole('switch', { name: 'Acme/Halcyon' });
      expect(toggle).toBeChecked();
      await user.click(toggle);
      await waitFor(() => {
        expect(sent('DELETE', '/api/v1/projects/halcyon/resources/')).toHaveLength(1);
      });
      expect(sent('POST', '/api/v1/projects/halcyon/resources')).toHaveLength(0);
    });
  });

  it('lists every allow-list repo in the picker when there is more than one page', async () => {
    const entry = (i: number) => ({
      repo: `acme/list-${String(i).padStart(2, '0')}`,
      bound: false,
    });
    server.use(
      http.get('/api/v1/threads/repos/available', ({ request }) =>
        new URL(request.url).searchParams.has('cursor')
          ? HttpResponse.json({
              source: 'allow_list',
              items: Array.from({ length: 10 }, (_, i) => entry(50 + i)),
              next_cursor: null,
            })
          : HttpResponse.json({
              source: 'allow_list',
              items: Array.from({ length: 50 }, (_, i) => entry(i)),
              next_cursor: 'page-2',
            }),
      ),
    );
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    const picker = await screen.findByRole('combobox', { name: 'Pick a repo from the allow-list' });
    expect(await within(picker).findByRole('option', { name: 'acme/list-59' })).toBeEnabled();
    expect(sent('GET', '/api/v1/threads/repos/available')).toHaveLength(2);
  });

  it('keeps the typed entry when the repo list cannot be loaded', async () => {
    server.use(
      http.get('/api/v1/threads/repos/available', () =>
        HttpResponse.json(
          { type: 'about:blank', title: 'Bad gateway', status: 502, code: 'bad_gateway' },
          { status: 502, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    expect(await screen.findByRole('textbox', { name: 'Repository (owner/name)' })).toBeVisible();
    expect(screen.queryByRole('table', { name: 'Repositories on GitHub' })).toBeNull();
  });

  it('keeps the typed entry when the picker is not available to the person', async () => {
    const user = userEvent.setup();
    await openProjects(OMAR, 'member');
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    expect(await screen.findByRole('textbox', { name: 'Repository (owner/name)' })).toBeVisible();
    await waitFor(() => {
      expect(sent('GET', '/api/v1/threads/repos/available?project=halcyon')).toHaveLength(1);
    });
    expect(screen.queryByRole('combobox', { name: 'Pick a repo from the allow-list' })).toBeNull();
  });

  it('edits the base branch with If-Match from the binding version, twice', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    const input = await screen.findByRole('textbox', { name: 'Base branch of acme/halcyon' });
    expect(screen.queryByRole('button', { name: 'Save base branch of acme/halcyon' })).toBeNull();
    await user.clear(input);
    await user.type(input, 'develop');
    await user.click(screen.getByRole('button', { name: 'Save base branch of acme/halcyon' }));
    await waitFor(() => {
      expect(sent('PATCH', '/resources/')).toHaveLength(1);
    });
    expect(sent('PATCH', '/resources/')[0]?.headers.get('if-match')).toBe('"1"');
    expect(bodyOf(sent('PATCH', '/resources/')[0])).toEqual({ config: { base_branch: 'develop' } });
    await waitFor(() => {
      expect(screen.getByRole('textbox', { name: 'Base branch of acme/halcyon' })).toHaveValue(
        'develop',
      );
    });
    const again = screen.getByRole('textbox', { name: 'Base branch of acme/halcyon' });
    await user.clear(again);
    await user.type(again, 'release');
    await user.click(screen.getByRole('button', { name: 'Save base branch of acme/halcyon' }));
    await waitFor(() => {
      expect(sent('PATCH', '/resources/')).toHaveLength(2);
    });
    expect(sent('PATCH', '/resources/')[1]?.headers.get('if-match')).toBe('"2"');
  });

  it('shows a refused base branch inline', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    const input = await screen.findByRole('textbox', { name: 'Base branch of acme/halcyon' });
    await user.clear(input);
    await user.type(input, 'bad branch');
    await user.click(screen.getByRole('button', { name: 'Save base branch of acme/halcyon' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/valid branch name/);
  });

  it('binds a repo by owner/name and base branch, and unbinds it', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    await user.type(
      await screen.findByRole('textbox', { name: 'Repository (owner/name)' }),
      'acme/halcyon-docs',
    );
    const base = screen.getByRole('textbox', { name: 'Base branch for the new repo' });
    await user.clear(base);
    await user.type(base, 'trunk');
    await user.click(screen.getByRole('button', { name: 'Add repo' }));
    expect(await screen.findByText('acme/halcyon-docs')).toBeVisible();
    expect(bodyOf(sent('POST', '/api/v1/projects/halcyon/resources')[0])).toEqual({
      kind: 'github_repo',
      external_id: 'acme/halcyon-docs',
      config: { base_branch: 'trunk' },
    });
    expect(screen.getByRole('textbox', { name: 'Base branch of acme/halcyon-docs' })).toHaveValue(
      'trunk',
    );

    await user.click(screen.getByRole('button', { name: 'Remove acme/halcyon-docs' }));
    // The allow-list picker lists the repo again once it is unbound, so look in the table.
    await waitFor(() => {
      expect(
        within(screen.getByRole('table', { name: 'Repos' })).queryByText('acme/halcyon-docs'),
      ).toBeNull();
    });
    expect(sent('DELETE', '/api/v1/projects/halcyon/resources/')).toHaveLength(1);
  });

  it('refuses a repo that is not owner/name before sending', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Repos');
    await user.type(
      await screen.findByRole('textbox', { name: 'Repository (owner/name)' }),
      'nope',
    );
    await user.click(screen.getByRole('button', { name: 'Add repo' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(/owner\/name/);
    expect(sent('POST', '/api/v1/projects/halcyon/resources')).toHaveLength(0);
  });
});

describe('Admin → Projects: Integrations', () => {
  it('groups the bindings by kind, lists repos read-only and shows the Stripe note', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Default');
    await openTab(user, 'Integrations');
    const table = await screen.findByRole('table', { name: 'Integration resources' });
    const stripe = within(table).getByRole('row', { name: /Stripe/ });
    expect(stripe).toHaveTextContent('Default Co. (live)');
    expect(stripe).not.toHaveTextContent('acct_default_live');
    const web = within(table).getByRole('row', { name: /Web tracker/ });
    expect(web).toHaveTextContent('acme.example');
    expect(web).toHaveTextContent('app.acme.example');
    const repos = within(table).getByRole('row', { name: /GitHub App/ });
    expect(repos).toHaveTextContent('acme/core');
    expect(repos).toHaveTextContent('Edit on the Repos tab');
    expect(within(repos).queryByRole('button')).toBeNull();
    expect(screen.getByText(/A Stripe account can belong to one project only/)).toBeVisible();
  });

  it('adds a resource by id and label and removes it', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Integrations');
    await user.type(
      await screen.findByRole('textbox', { name: 'Resource id for Web tracker' }),
      'docs.halcyon.example',
    );
    await user.type(screen.getByRole('textbox', { name: 'Label for Web tracker' }), 'Docs site');
    await user.click(screen.getByRole('button', { name: 'Add Web tracker resource' }));
    expect(await screen.findByText('Docs site')).toBeVisible();
    expect(bodyOf(sent('POST', '/api/v1/projects/halcyon/resources')[0])).toEqual({
      kind: 'web_property',
      external_id: 'docs.halcyon.example',
      label: 'Docs site',
    });
    await user.click(screen.getByRole('button', { name: 'Remove Docs site' }));
    await waitFor(() => {
      expect(screen.queryByText('Docs site')).toBeNull();
    });
    expect(sent('DELETE', '/api/v1/projects/halcyon/resources/')).toHaveLength(1);
  });

  it('shows the server conflict inline when a Stripe account belongs to another project', async () => {
    const user = userEvent.setup();
    await openProjects();
    await openProject(user, 'Halcyon');
    await openTab(user, 'Integrations');
    await user.type(
      await screen.findByRole('textbox', { name: 'Resource id for Stripe' }),
      'acct_default_live',
    );
    await user.click(screen.getByRole('button', { name: 'Add Stripe resource' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'This resource is already bound by another project',
    );
  });
});

describe('Admin → Projects: who sees what', () => {
  it('lets a project admin reach Admin → Projects, with their projects only and read-only where they are a member', async () => {
    const user = userEvent.setup();
    await openProjects(OMAR, 'member');
    const table = await screen.findByRole('table', { name: 'Projects' });
    expect(within(table).queryByRole('row', { name: /\/fernhill/ })).toBeNull();
    expect(within(table).queryByRole('row', { name: /\/orchard/ })).toBeNull();
    expect(screen.queryByRole('button', { name: 'New project' })).toBeNull();
    const nav = screen.getByRole('navigation', { name: 'Admin sections' });
    expect(
      within(nav)
        .getAllByRole('link')
        .map((a) => a.textContent),
    ).toEqual(['Projects']);

    // Omar is only a member of Default: every control is read-only.
    await openProject(user, 'Default');
    expect(await screen.findByRole('textbox', { name: 'Name' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Archive' })).toBeDisabled();
    expect(screen.queryByRole('button', { name: 'Save changes' })).toBeNull();
    await openTab(user, 'Modules');
    expect(await screen.findByRole('switch', { name: 'Tasks' })).toHaveAttribute(
      'aria-disabled',
      'true',
    );
    expect(screen.queryByRole('button', { name: /^CRM: Set up/ })).toBeNull();
    await openTab(user, 'Members');
    // Not Maya: the wrapt shows its fixture name for the signed-in person's own row too.
    expect(await screen.findByRole('combobox', { name: 'Role of Tom Becker' })).toBeDisabled();
    expect(screen.queryByRole('combobox', { name: 'Add a person' })).toBeNull();
    await openTab(user, 'Repos');
    expect(await screen.findByText('acme/core')).toBeVisible();
    expect(screen.queryByRole('textbox', { name: 'Repository (owner/name)' })).toBeNull();
  });

  it('lets a project admin manage a project they administer but not archive it', async () => {
    const user = userEvent.setup();
    await openProjects(OMAR, 'member');
    await openProject(user, 'Halcyon');
    expect(await screen.findByRole('textbox', { name: 'Name' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Archive' })).toBeDisabled();
    await openTab(user, 'Modules');
    expect(await screen.findByRole('switch', { name: 'Tasks' })).not.toHaveAttribute(
      'aria-disabled',
      'true',
    );
    // The CRM's setup is for project admins too.
    expect(screen.getByRole('button', { name: /^CRM: Set up/ })).toBeVisible();
  });

  it('shows the no-access state to a member who administers no project', async () => {
    await openProjects(INES, 'member');
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
    expect(screen.queryByRole('table', { name: 'Projects' })).toBeNull();
  });

  it('keeps the other sections for workspace admins: a project admin gets no-access on Users', async () => {
    signed = signInMock(OMAR);
    initProjects({
      ...mockBootstrap,
      isolation: false,
      projects: mockProjectsBootstrap(signed.userId, 'member').projects,
    });
    await renderShell('/admin/users', { role: 'member', userId: signed.userId, api: signed.api });
    expect(await screen.findByRole('heading', { name: 'Admin is for admins' })).toBeVisible();
  });
});

describe('Admin → Projects: New project', () => {
  afterEach(() => {
    resetMockPlugins();
  });

  async function openDialog(user: ReturnType<typeof userEvent.setup>) {
    await user.click(await screen.findByRole('button', { name: 'New project' }));
    return screen.findByRole('dialog', { name: 'New project' });
  }

  /** Opens one of the dialog's pills; its menu is the popover named after the property. */
  async function openPill(
    user: ReturnType<typeof userEvent.setup>,
    dialog: HTMLElement,
    name: string,
  ) {
    await user.click(await within(dialog).findByRole('button', { name: new RegExp(`^${name}: `) }));
    return screen.findByRole('dialog', { name });
  }

  /** Types an address in the Address pill's menu. */
  async function typeAddress(
    user: ReturnType<typeof userEvent.setup>,
    dialog: HTMLElement,
    value: string,
  ) {
    const menu = await openPill(user, dialog, 'Address');
    const address = within(menu).getByRole('textbox', { name: 'Address' });
    await user.clear(address);
    await user.type(address, value);
  }

  it('looks like New task: a borderless name and description, pills, and no currency', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await waitFor(() => {
      expect(within(dialog).getByRole('textbox', { name: 'Name' })).toHaveFocus();
    });
    expect(within(dialog).getByRole('textbox', { name: 'Description' })).toBeVisible();
    const pills = within(dialog).getByRole('group', { name: 'Properties' });
    expect(within(pills).getByRole('button', { name: /^Address: / })).toBeVisible();
    expect(within(pills).getByRole('button', { name: /^Modules: / })).toBeVisible();
    expect(within(pills).getByRole('button', { name: 'Repos: Repos' })).toBeVisible();
    expect(within(dialog).queryByRole('combobox', { name: 'Currency' })).toBeNull();
    expect(within(dialog).queryByText('Currency')).toBeNull();
  });

  it('validates the name and the address before sending', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('Name the project.');

    const name = within(dialog).getByRole('textbox', { name: 'Name' });
    await user.type(name, 'Quarry Labs');
    // The address follows the name until it is edited.
    expect(within(dialog).getByRole('button', { name: 'Address: /quarry-labs' })).toBeVisible();

    for (const [value, message] of [
      ['1quarry', /2 to 40 lowercase letters/],
      ['x', /2 to 40 lowercase letters/],
      ['Quarry', /2 to 40 lowercase letters/],
      ['crm', /reserved/],
      ['inbox', /reserved/],
      ['settings', /reserved/],
    ] as const) {
      await typeAddress(user, dialog, value);
      await user.click(within(dialog).getByRole('button', { name: 'Create project' }));
      expect(await within(dialog).findByRole('alert')).toHaveTextContent(message);
    }
    expect(sent('POST', '/api/v1/projects')).toHaveLength(0);
  });

  it('shows a taken name or address from the server in the dialog and stays open', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Halcyon');
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));
    expect(await within(dialog).findByRole('alert')).toHaveTextContent('The name is taken');
    const name = within(dialog).getByRole('textbox', { name: 'Name' });
    await user.clear(name);
    await user.type(name, 'Another one');
    await typeAddress(user, dialog, 'halcyon');
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));
    await waitFor(() => {
      expect(within(dialog).getByRole('alert')).toHaveTextContent('The slug is taken');
    });
    expect(screen.getByRole('dialog', { name: 'New project' })).toBeVisible();
  });

  it('creates the project, switches off the unchecked modules, adds the extra admins, in that order, and opens it', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    await user.type(within(dialog).getByRole('textbox', { name: 'Description' }), 'Stone supply');
    const modules = await openPill(user, dialog, 'Modules');
    await user.click(within(modules).getByRole('switch', { name: 'Notes' }));
    await user.click(within(modules).getByRole('switch', { name: 'Loops' }));
    // The fixture registry has ten of the twelve modules (no Boards, no Campaigns).
    expect(within(dialog).getByRole('button', { name: 'Modules: 8 of 10 modules' })).toBeVisible();
    const admins = await openPill(user, dialog, 'Admins');
    await user.click(within(admins).getByRole('combobox', { name: 'Additional admins' }));
    await user.click(await screen.findByRole('option', { name: /Tom Becker/ }));
    // A click on the dialog's own title closes the people list and the menu.
    await user.click(within(dialog).getByText('New project'));
    await user.click(within(dialog).getByText('New project'));
    expect(within(dialog).getByRole('button', { name: 'Admins: You + 1' })).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));

    expect(await screen.findByRole('heading', { level: 3, name: 'Quarry Labs' })).toBeVisible();
    expect(screen.queryByRole('dialog', { name: 'New project' })).toBeNull();
    expect(screen.queryByRole('alert')).toBeNull();

    // The order: create, then the module switches, then the members.
    const order = writes()
      .map((r) => `${r.method} ${new URL(r.url).pathname}`)
      .filter((line) => line.includes('/projects'));
    expect(order[0]).toBe('POST /api/v1/projects');
    const disabled = order.filter((line) => line.endsWith(':disable'));
    expect(disabled.sort()).toEqual([
      'POST /api/v1/projects/quarry-labs/modules/loops:disable',
      'POST /api/v1/projects/quarry-labs/modules/notes:disable',
    ]);
    expect(order.at(-1)).toBe('POST /api/v1/projects/quarry-labs/members');
    // No currency: the server's default applies.
    expect(bodyOf(sent('POST', '/api/v1/projects')[0])).toEqual({
      name: 'Quarry Labs',
      slug: 'quarry-labs',
      description: 'Stone supply',
    });
    expect(sent('POST', '/api/v1/projects')[0]?.headers.get('idempotency-key')).toBeTruthy();

    // What the server holds: the switches and the extra admin persisted.
    const modulesHeld = await signed.api.request<{
      items: { module: string; enabled: boolean }[];
    }>('GET', '/api/v1/projects/{slug}/modules', { pathParams: { slug: 'quarry-labs' } });
    const off = (modulesHeld.data?.items ?? []).filter((m) => !m.enabled).map((m) => m.module);
    expect(off.sort()).toEqual(['loops', 'notes']);
    const members = await signed.api.request<{ items: { user_id: string; role: string }[] }>(
      'GET',
      '/api/v1/projects/{slug}/members',
      { pathParams: { slug: 'quarry-labs' } },
    );
    expect(members.data?.items.find((m) => m.user_id === idOf(1))?.role).toBe('admin');
    expect(members.data?.items.find((m) => m.user_id === idOf(0))?.role).toBe('admin');
  });

  it('offers only the modules of the installed plugins, and switches nothing else off', async () => {
    setMockPluginState('notes', 'disabled');
    setMockPluginState('meetings', 'purged');
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    // Ten modules in the fixture registry, less the two whose plugins are not installed.
    const pill = await within(dialog).findByRole('button', { name: 'Modules: All 8 modules' });
    await user.click(pill);
    const menu = await screen.findByRole('dialog', { name: 'Modules' });
    expect(within(menu).queryByRole('switch', { name: 'Notes' })).toBeNull();
    expect(within(menu).queryByRole('switch', { name: 'Meetings' })).toBeNull();
    expect(within(menu).getByRole('switch', { name: 'CRM' })).toBeChecked();
    await user.click(within(dialog).getByText('New project'));
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));
    expect(await screen.findByRole('heading', { level: 3, name: 'Quarry Labs' })).toBeVisible();
    expect(writes().filter((r) => r.url.includes(':disable'))).toHaveLength(0);
  });

  it('leaves the admins out when nobody else is in Wrapt', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    mockState.users = mockState.users.filter((u) => u.id === signed.userId);
    const dialog = await openDialog(user);
    await within(dialog).findByRole('button', { name: /^Modules: / });
    // The users list has answered: still no Admins pill.
    await waitFor(() => {
      expect(sent('GET', '/api/v1/admin/users').length).toBeGreaterThan(0);
    });
    expect(within(dialog).queryByRole('button', { name: /^Admins: / })).toBeNull();
    expect(within(dialog).queryByText(/First admin/)).toBeNull();
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));
    expect(await screen.findByRole('heading', { level: 3, name: 'Quarry Labs' })).toBeVisible();
    expect(sent('POST', '/api/v1/projects/quarry-labs/members')).toHaveLength(0);
  });

  /** `GET /admin/users` in two pages: the signed-in admin and others with the given statuses. */
  function pagedUsers(first: AdminUser['status'][], second: AdminUser['status'][]) {
    const me = mockState.users.find((u) => u.id === signed.userId);
    const others = mockState.users.filter((u) => u.id !== signed.userId);
    if (me === undefined) throw new Error('the signed-in admin is not a mock user');
    const withStatus = (statuses: AdminUser['status'][], from: number) =>
      statuses.map((status, i) => ({ ...others[from + i], status }) as AdminUser);
    server.use(
      http.get('/api/v1/admin/users', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        return cursor === 'page-2'
          ? HttpResponse.json({ items: withStatus(second, first.length), next_cursor: null })
          : HttpResponse.json({ items: [me, ...withStatus(first, 0)], next_cursor: 'page-2' });
      }),
    );
  }

  it('reads every page of users: inactive accounts alone leave the admins out', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    pagedUsers(['deactivated', 'suspended'], ['deactivated']);
    const dialog = await openDialog(user);
    await waitFor(() => {
      expect(sent('GET', 'cursor=page-2')).toHaveLength(1);
    });
    await within(dialog).findByRole('button', { name: /^Modules: / });
    expect(within(dialog).queryByRole('button', { name: /^Admins: / })).toBeNull();
  });

  it('offers the admins when another active person is on a later page of users', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    pagedUsers(['deactivated'], ['active']);
    const dialog = await openDialog(user);
    expect(await within(dialog).findByRole('button', { name: 'Admins: Admin: you' })).toBeVisible();
  });

  it('creates with Enter in the Address menu, whose field is outside the form in the page', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    await typeAddress(user, dialog, 'quarry');
    await user.keyboard('{Enter}');
    expect(await screen.findByRole('heading', { level: 3, name: 'Quarry Labs' })).toBeVisible();
    expect(bodyOf(sent('POST', '/api/v1/projects')[0])).toEqual({
      name: 'Quarry Labs',
      slug: 'quarry',
    });
  });

  it('binds the picked repositories with their default branch and opens the Repos tab', async () => {
    mockGithubRepos.push(
      { repo: 'acme-example/aaa', private: true, default_branch: 'trunk' },
      { repo: 'acme-example/bbb', private: false, default_branch: 'main' },
    );
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    const menu = await openPill(user, dialog, 'Repos');
    expect(await within(menu).findByText('Repositories on GitHub')).toBeVisible();
    await user.click(await within(menu).findByRole('switch', { name: 'acme-example/aaa' }));
    await user.click(within(menu).getByRole('switch', { name: 'acme-example/bbb' }));
    await user.click(within(menu).getByRole('switch', { name: 'acme-example/bbb' }));
    expect(within(dialog).getByRole('button', { name: 'Repos: aaa' })).toBeVisible();
    // The list is read with no project: the project does not exist yet.
    expect(sent('GET', '/api/v1/threads/repos/available')[0]?.url).not.toContain('project=');
    await user.click(within(dialog).getByText('New project'));
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));

    expect(
      await screen.findByRole('textbox', { name: 'Base branch of acme-example/aaa' }),
    ).toHaveValue('trunk');
    expect(sent('POST', '/api/v1/projects/quarry-labs/resources').map(bodyOf)).toEqual([
      {
        kind: 'github_repo',
        external_id: 'acme-example/aaa',
        connection_id: uuid('c300', 1),
        config: { base_branch: 'trunk' },
      },
    ]);
  });

  it('says which repository could not be added and opens the Repos tab', async () => {
    mockGithubRepos.push({ repo: 'acme-example/aaa', private: true, default_branch: 'trunk' });
    server.use(
      http.post('/api/v1/projects/:slug/resources', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/internal',
            title: 'The binding could not be saved',
            status: 500,
            code: 'internal',
          },
          { status: 500, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    const menu = await openPill(user, dialog, 'Repos');
    await user.click(await within(menu).findByRole('switch', { name: 'acme-example/aaa' }));
    await user.click(within(dialog).getByText('New project'));
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));

    const notice = await screen.findByRole('alert');
    expect(notice).toHaveTextContent('Adding acme-example/aaa failed');
    expect(notice).toHaveTextContent(/Repos tab/);
    const nav = screen.getByRole('navigation', { name: 'Project sections' });
    expect(within(nav).getByRole('button', { name: 'Repos' })).toHaveAttribute(
      'aria-current',
      'page',
    );
  });

  it('creates with mod+Enter from the name (Ctrl here: the fixture platform is not a Mac)', async () => {
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    expect(within(dialog).getByText('Ctrl+↵')).toBeVisible();
    await user.keyboard('{Control>}{Enter}{/Control}');
    expect(await screen.findByRole('heading', { level: 3, name: 'Quarry Labs' })).toBeVisible();
    expect(sent('POST', '/api/v1/projects')).toHaveLength(1);
  });

  it('keeps the project and says which step failed when a later step fails', async () => {
    server.use(
      http.post('/api/v1/projects/:slug/modules/:module\\:disable', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/internal',
            title: 'The switch could not be saved',
            status: 500,
            code: 'internal',
          },
          { status: 500, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    const modules = await openPill(user, dialog, 'Modules');
    await user.click(within(modules).getByRole('switch', { name: 'Notes' }));
    await user.click(within(dialog).getByText('New project'));
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));

    expect(await screen.findByRole('heading', { level: 3, name: 'Quarry Labs' })).toBeVisible();
    const notice = await screen.findByRole('alert');
    expect(notice).toHaveTextContent('Turning off Notes failed');
    expect(notice).toHaveTextContent(/Modules tab/);
    // The project is kept: it is in the list and Notes is still on.
    const project = await signed.api.request('GET', '/api/v1/projects/{slug}', {
      pathParams: { slug: 'quarry-labs' },
    });
    expect(project.response.status).toBe(200);
    const nav = screen.getByRole('navigation', { name: 'Project sections' });
    await user.click(within(nav).getByRole('button', { name: 'Modules' }));
    expect(await screen.findByRole('switch', { name: 'Notes' })).toBeChecked();
  });

  it('keeps the created project and unlocks the dialog when the refresh afterwards fails', async () => {
    // The bootstrap read fails only once the project exists: the create itself succeeded.
    let created = false;
    const watch = ({ request }: { request: Request }) => {
      if (request.method === 'POST' && new URL(request.url).pathname === '/api/v1/projects') {
        created = true;
      }
    };
    server.events.on('request:start', watch);
    server.use(
      http.get('/api/v1/bootstrap', () =>
        created
          ? HttpResponse.json(
              {
                type: 'https://wrapt.example/problems/internal',
                title: 'Down',
                status: 500,
                code: 'internal',
              },
              { status: 500, headers: { 'Content-Type': 'application/problem+json' } },
            )
          : undefined,
      ),
    );
    const user = userEvent.setup();
    await openProjects(MAYA, 'admin', true);
    const dialog = await openDialog(user);
    await user.type(within(dialog).getByRole('textbox', { name: 'Name' }), 'Quarry Labs');
    await user.click(within(dialog).getByRole('button', { name: 'Create project' }));

    expect(await screen.findByRole('heading', { level: 3, name: 'Quarry Labs' })).toBeVisible();
    expect(screen.queryByRole('dialog', { name: 'New project' })).toBeNull();
    expect(await screen.findByRole('alert')).toHaveTextContent(/could not be refreshed/);
    const project = await signed.api.request('GET', '/api/v1/projects/{slug}', {
      pathParams: { slug: 'quarry-labs' },
    });
    expect(project.response.status).toBe(200);
    server.events.removeListener('request:start', watch);
  });

  it('hides New project while isolation is off', async () => {
    setIsolation(false);
    await openProjects();
    await screen.findByRole('table', { name: 'Projects' });
    expect(screen.queryByRole('button', { name: 'New project' })).toBeNull();
  });

  it('shows New project once isolation is on', async () => {
    await openProjects(MAYA, 'admin', true);
    expect(await screen.findByRole('button', { name: 'New project' })).toBeVisible();
  });

  it('disables New project while the server is in read-only maintenance', async () => {
    maintenanceStore.getState().setMaintenance({ read_only: true });
    await openProjects(MAYA, 'admin', true);
    expect(await screen.findByRole('button', { name: 'New project' })).toBeDisabled();
  });
});

describe('Admin → Projects: Runner for threads (OV4e)', () => {
  const panel = async () =>
    within(await screen.findByRole('region', { name: 'Runner for threads' }));
  const openRepos = async (index: number, role: Role, project: string) => {
    const user = userEvent.setup();
    await openProjects(index, role);
    await openProject(user, project);
    await openTab(user, 'Repos');
    return user;
  };

  it('shows the project default with its state, next to the skills', async () => {
    await openRepos(MAYA, 'admin', 'Halcyon');
    const runner = await panel();
    expect(await runner.findByText('k8s-prod')).toBeVisible();
    expect(runner.getByText('Online')).toBeVisible();
    expect(runner.getByText('(project default)')).toBeVisible();
    expect(runner.getByText(/Threads in this project run on/)).toBeVisible();
    expect(runner.getByRole('button', { name: 'Change' })).toBeVisible();
    expect(screen.getByRole('region', { name: 'Skills for threads' })).toBeVisible();
    expect(sent('GET', '/api/v1/threads/runners?project=halcyon')).toHaveLength(1);
  });

  it('shows the instance default and its state when the project has none', async () => {
    await openRepos(MAYA, 'admin', 'Fernhill');
    const runner = await panel();
    expect(await runner.findByText('Instance default:')).toBeVisible();
    expect(runner.getByText('default')).toBeVisible();
    expect(runner.getByText('Online')).toBeVisible();
    expect(runner.queryByText('(project default)')).toBeNull();
    expect(runner.queryByRole('alert')).toBeNull();
  });

  it('says why a default that takes no new threads cannot be used', async () => {
    seedRunnerStates();
    mockRunners.projectDefaults.set('fernhill', 'mac-mini');
    await openRepos(MAYA, 'admin', 'Fernhill');
    const runner = await panel();
    expect(await runner.findByText('Draining')).toBeVisible();
    const alert = runner.getByRole('alert');
    expect(alert).toHaveTextContent('mac-mini is draining.');
    expect(alert).toHaveTextContent(
      'New threads cannot start in this project until you choose another runner; a person can still pick a runner when starting a thread.',
    );
  });

  it.each([
    ['lab-docker', 'Turned off', 'is turned off.'],
    ['old-lab', 'Unpaired', 'was unpaired.'],
  ])('shows %s as "%s", never as Disabled', async (name, word, why) => {
    seedRunnerStates();
    mockRunners.projectDefaults.set('halcyon', name);
    await openRepos(MAYA, 'admin', 'Halcyon');
    const runner = await panel();
    expect(await runner.findByText(word)).toBeVisible();
    expect(runner.queryByText('Disabled')).toBeNull();
    expect(runner.getByRole('alert')).toHaveTextContent(`${name} ${why}`);
  });

  it('says no runner is set when neither the project nor the instance names one', async () => {
    mockRunners.instanceDefault = null;
    await openRepos(MAYA, 'admin', 'Fernhill');
    const runner = await panel();
    expect(await runner.findByText('No instance default.')).toBeVisible();
    expect(runner.getByRole('alert')).toHaveTextContent('No runner is set.');
    expect(runner.getByRole('alert')).toHaveTextContent('until you choose one');
  });

  it('lets a workspace admin change the project default through :setProjectDefault', async () => {
    const user = await openRepos(MAYA, 'admin', 'Halcyon');
    await user.click(await (await panel()).findByRole('button', { name: 'Change' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Runner for threads in Halcyon' }),
    );
    expect(
      dialog.getByText(
        'The default for new threads here. A person can pick another runner when they start a thread.',
      ),
    ).toBeVisible();
    expect(await dialog.findByRole('option', { name: /k8s-prod/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(
      dialog.getByRole('option', { name: /Use the instance default \(default\)/ }),
    ).toBeVisible();
    await user.click(dialog.getByRole('option', { name: /k8s-staging/ }));
    expect(dialog.getByRole('option', { name: /k8s-staging/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(sent('POST', '/api/v1/admin/runners:setProjectDefault')).toHaveLength(1);
    });
    expect(bodyOf(sent('POST', '/api/v1/admin/runners:setProjectDefault')[0])).toEqual({
      project: 'halcyon',
      name: 'k8s-staging',
    });
    expect(await screen.findByText('Halcyon runs threads on k8s-staging by default')).toBeVisible();
    expect(await (await panel()).findByText('k8s-staging')).toBeVisible();
    expect(screen.queryByRole('dialog', { name: 'Runner for threads in Halcyon' })).toBeNull();
  });

  it('removes the project default by choosing the instance default', async () => {
    const user = await openRepos(MAYA, 'admin', 'Halcyon');
    await user.click(await (await panel()).findByRole('button', { name: 'Change' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Runner for threads in Halcyon' }),
    );
    await user.click(await dialog.findByRole('option', { name: /Use the instance default/ }));
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    await waitFor(() => {
      expect(bodyOf(sent('POST', '/api/v1/admin/runners:setProjectDefault')[0])).toEqual({
        project: 'halcyon',
        name: null,
      });
    });
    expect(await screen.findByText('Halcyon uses the instance default runner')).toBeVisible();
    expect(await (await panel()).findByText('Instance default:')).toBeVisible();
  });

  it('lists a draining runner but does not let it be chosen; turned-off and unpaired ones are not listed', async () => {
    seedRunnerStates();
    const user = await openRepos(MAYA, 'admin', 'Halcyon');
    await user.click(await (await panel()).findByRole('button', { name: 'Change' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Runner for threads in Halcyon' }),
    );
    const draining = await dialog.findByRole('option', { name: /mac-mini/ });
    expect(draining).toHaveAttribute('aria-disabled', 'true');
    expect(within(draining).getByText('Draining')).toBeVisible();
    await user.click(draining);
    expect(draining).toHaveAttribute('aria-selected', 'false');
    expect(dialog.getByRole('option', { name: /k8s-prod/ })).toHaveAttribute(
      'aria-selected',
      'true',
    );
    expect(dialog.queryByRole('option', { name: /lab-docker/ })).toBeNull();
    expect(dialog.queryByRole('option', { name: /old-lab/ })).toBeNull();
    expect(
      dialog.getByText(
        'Draining runners take no new threads, so they cannot be chosen. Turned-off and unpaired runners are not listed.',
      ),
    ).toBeVisible();
    // The full runner and the one never connected can be chosen: the thread waits for them.
    expect(dialog.getByRole('option', { name: /build-box/ })).not.toHaveAttribute('aria-disabled');
    expect(dialog.getByRole('option', { name: /edge-arm/ })).not.toHaveAttribute('aria-disabled');
  });

  it('shows the slots of a full runner in the choice', async () => {
    seedRunnerStates();
    const user = await openRepos(MAYA, 'admin', 'Halcyon');
    await user.click(await (await panel()).findByRole('button', { name: 'Change' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Runner for threads in Halcyon' }),
    );
    const full = await dialog.findByRole('option', { name: /build-box/ });
    expect(within(full).getByText('Full')).toBeVisible();
    expect(within(full).getByText('2/2')).toBeVisible();
  });

  it('words a refusal in the dialog and keeps it open', async () => {
    const user = await openRepos(MAYA, 'admin', 'Halcyon');
    server.use(
      http.post('/api/v1/admin/runners\\:setProjectDefault', () =>
        HttpResponse.json(
          {
            type: 'about:blank',
            title: 'Refused',
            status: 409,
            code: 'conflict',
            reason: 'runner_retired',
          },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    await user.click(await (await panel()).findByRole('button', { name: 'Change' }));
    const dialog = within(
      await screen.findByRole('dialog', { name: 'Runner for threads in Halcyon' }),
    );
    await user.click(await dialog.findByRole('option', { name: /k8s-staging/ }));
    await user.click(dialog.getByRole('button', { name: 'Save' }));
    expect(await dialog.findByRole('alert')).toBeVisible();
    expect(screen.getByRole('dialog', { name: 'Runner for threads in Halcyon' })).toBeVisible();
  });

  it('shows a project admin who is not a workspace admin the panel read-only', async () => {
    await openRepos(OMAR, 'member', 'Halcyon');
    const runner = await panel();
    expect(await runner.findByText('k8s-prod')).toBeVisible();
    expect(runner.getByText('Online')).toBeVisible();
    expect(runner.queryByRole('button', { name: 'Change' })).toBeNull();
    expect(runner.getByText('Only workspace administrators change it.')).toBeVisible();
  });

  it('tells a member that an administrator chooses another runner', async () => {
    seedRunnerStates();
    mockRunners.projectDefaults.set('halcyon', 'mac-mini');
    await openRepos(OMAR, 'member', 'Halcyon');
    const runner = await panel();
    expect(await runner.findByRole('alert')).toHaveTextContent(
      'New threads cannot start in this project until an administrator chooses another runner',
    );
  });
});
