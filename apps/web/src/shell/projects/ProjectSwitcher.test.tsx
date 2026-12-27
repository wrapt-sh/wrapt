import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createStubApi, type PlatformApi } from '@/data/api';
import { mockBootstrap } from '@/shell/mocks/user';
import type { Role } from '@/shell/sdk';
import { runAxe } from '@/test/axe';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import type { ProjectListEntry, WorkspaceProject } from './api';
import { initProjects, lastProjectKey, resetProjects, type BootstrapProject } from './store';

const mod = (id: string, enabled: boolean) => ({ id, enabled });
const NAMES: Record<string, string> = {
  default: 'Default',
  halcyon: 'Halcyon',
  fernhill: 'Fernhill',
  orchard: 'Orchard',
};

function member(
  slug: string,
  role: 'admin' | 'member',
  off: readonly string[] = [],
): BootstrapProject {
  return {
    id: `019a0000-0000-7000-8000-0000000000${slug.length.toString().padStart(2, '0')}`,
    slug,
    name: NAMES[slug] ?? slug,
    role,
    modules: ['tasks', 'meetings', 'crm'].map((id) => mod(id, !off.includes(id))),
  };
}

const workspaceProject = (
  slug: string,
  status: 'active' | 'archived' = 'active',
): WorkspaceProject => ({
  id: `019a0000-0000-7000-8000-0000000001${slug.length.toString().padStart(2, '0')}`,
  slug,
  name: NAMES[slug] ?? slug,
  description: '',
  currency: 'USD',
  status,
  created_at: '2026-11-01T00:00:00Z',
  updated_at: '2026-11-01T00:00:00Z',
  version: 1,
});

const entry = (
  slug: string,
  role: 'admin' | 'member' | null,
  modulesOff: string[] = [],
  status: 'active' | 'archived' = 'active',
): ProjectListEntry => ({ project: workspaceProject(slug, status), role, modules_off: modulesOff });

// The list says whose projects they are: `role` is null where a workspace admin is no member.
const ALL_PROJECTS = [
  entry('default', 'admin'),
  entry('halcyon', 'member', ['meetings']),
  entry('fernhill', null, ['crm']),
  entry('orchard', null, [], 'archived'),
];

function boot(projects: BootstrapProject[], isolation = true) {
  initProjects({
    ...mockBootstrap,
    isolation,
    user: { ...mockBootstrap.user, id: 'u-admin' },
    projects,
  });
}

function apiWithAll(): { api: PlatformApi; request: ReturnType<typeof vi.fn> } {
  // The project list and a project lookup have rows; any other read (the inbox, say) is an
  // empty page.
  const request = vi.fn(
    (_method: string, path: string, options?: { pathParams?: { slug?: string } }) => {
      let data: unknown = { items: [] };
      if (path === '/api/v1/projects') data = { items: ALL_PROJECTS };
      if (path === '/api/v1/projects/{slug}') {
        const found = ALL_PROJECTS.find((e) => e.project.slug === options?.pathParams?.slug);
        data = found?.project;
      }
      return Promise.resolve({ data, response: new Response(null, { status: 200 }) });
    },
  );
  return { api: createStubApi({ request } as Partial<PlatformApi>), request };
}

async function open(url: string, role: Role = 'admin') {
  const { api, request } = apiWithAll();
  const services = createFixtureServices({ role, userId: 'u-admin', api });
  const app = await renderApp(url, { services });
  return { ...app, request };
}

const button = () => screen.getByRole('button', { name: /^Project: / });

beforeEach(() => {
  localStorage.clear();
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('ProjectSwitcher', () => {
  it('is not rendered while isolation is off', async () => {
    boot([member('default', 'admin')], false);
    await open('/tasks');
    expect(screen.queryByRole('button', { name: /^Project: / })).toBeNull();
  });

  it('shows the current project in the button, by name', async () => {
    boot([member('default', 'admin'), member('halcyon', 'member')]);
    await open('/halcyon/tasks', 'member');
    expect(button()).toHaveAccessibleName('Project: Halcyon');
    // The name is shown on hover and focus in a rail tooltip, not in a title.
    expect(button()).not.toHaveAttribute('title');
    await userEvent.hover(button());
    expect(await screen.findByRole('tooltip')).toHaveTextContent('Project: Halcyon');
    expect(within(button()).getByText('Halcyon')).toBeVisible();
  });

  it('lists the person’s projects with their role and marks the current one', async () => {
    boot([member('default', 'member'), member('halcyon', 'member')]);
    await open('/halcyon/tasks', 'member');
    await userEvent.setup().click(button());
    const menu = await screen.findByRole('menu', { name: 'Projects' });
    expect(within(menu).getByText('Your projects')).toBeVisible();
    const items = within(menu).getAllByRole('menuitem');
    expect(items.map((i) => i.textContent)).toEqual(['DefaultMember', 'HalcyonMember']);
    expect(within(menu).getByRole('menuitem', { name: /^Halcyon/ })).toHaveAttribute(
      'aria-current',
      'true',
    );
    expect(within(menu).getByRole('menuitem', { name: /^Default/ })).not.toHaveAttribute(
      'aria-current',
    );
    expect(within(menu).queryByText('Other projects')).toBeNull();
    expect(within(menu).queryByRole('menuitem', { name: 'Manage projects' })).toBeNull();
  });

  it('lets a workspace admin see the other active projects and manage them', async () => {
    boot([member('default', 'admin')]);
    const { request } = await open('/default/tasks', 'admin');
    await userEvent.setup().click(button());
    const menu = await screen.findByRole('menu', { name: 'Projects' });
    expect(await within(menu).findByText('Other projects')).toBeVisible();
    const other = within(menu).getByRole('menuitem', { name: /^Fernhill/ });
    expect(other).toHaveTextContent('Workspace admin');
    // Halcyon and Fernhill are active; Orchard is archived and never listed here.
    expect(within(menu).queryByRole('menuitem', { name: /^Orchard/ })).toBeNull();
    expect(within(menu).getByRole('menuitem', { name: 'Manage projects' })).toHaveAttribute(
      'href',
      '/admin/projects',
    );
    expect(request).toHaveBeenCalledWith(
      'GET',
      '/api/v1/projects',
      expect.objectContaining({ query: { scope: 'all' } }),
    );
  });

  it('partitions a workspace admin’s projects by membership, not by the bootstrap', async () => {
    // The real bootstrap lists every active project as `admin` for a workspace admin.
    boot([member('default', 'admin'), member('halcyon', 'admin'), member('fernhill', 'admin')]);
    await open('/default/tasks', 'admin');
    await userEvent.setup().click(button());
    const menu = await screen.findByRole('menu', { name: 'Projects' });
    expect(await within(menu).findByText('Other projects')).toBeVisible();
    const items = within(menu)
      .getAllByRole('menuitem')
      .map((i) => i.textContent);
    expect(items).toEqual([
      'DefaultAdmin',
      'HalcyonMember',
      'FernhillWorkspace admin',
      'Manage projects',
    ]);
  });

  it('shows Manage projects to a project admin who is not a workspace admin, without the others', async () => {
    boot([member('default', 'member'), member('halcyon', 'admin')]);
    const { request } = await open('/default/tasks', 'member');
    await userEvent.setup().click(button());
    const menu = await screen.findByRole('menu', { name: 'Projects' });
    expect(within(menu).getByRole('menuitem', { name: 'Manage projects' })).toBeVisible();
    expect(within(menu).queryByText('Other projects')).toBeNull();
    // The shell makes other calls; the list of every project is the one this person never needs.
    expect(request).not.toHaveBeenCalledWith('GET', '/api/v1/projects', expect.anything());
  });

  it('keeps the module when the target has it on, and remembers the project', async () => {
    boot([member('default', 'admin'), member('halcyon', 'member')]);
    const { router } = await open('/default/tasks', 'admin');
    await userEvent.setup().click(button());
    await userEvent.setup().click(await screen.findByRole('menuitem', { name: /^Halcyon/ }));
    await waitFor(() => {
      expect(router.state.location.publicHref).toBe('/halcyon/tasks');
    });
    expect(localStorage.getItem(lastProjectKey('u-admin'))).toBe('halcyon');
  });

  it('goes to the project’s Home when the target has the module off', async () => {
    boot([member('default', 'admin'), member('halcyon', 'member', ['meetings'])]);
    const { router } = await open('/default/meetings', 'admin');
    await userEvent.setup().click(button());
    await userEvent.setup().click(await screen.findByRole('menuitem', { name: /^Halcyon/ }));
    await waitFor(() => {
      expect(router.state.location.publicHref).toBe('/halcyon');
    });
  });

  it('uses the module list of a project the person is not in to decide', async () => {
    boot([member('default', 'admin')]);
    const { router } = await open('/default/crm', 'admin');
    const user = userEvent.setup();
    await user.click(button());
    // Fernhill has CRM off in the list entry.
    await user.click(await screen.findByRole('menuitem', { name: /^Fernhill/ }));
    await waitFor(() => {
      expect(router.state.location.publicHref).toBe('/fernhill');
    });
  });

  it('goes to the project’s Home from a shell page', async () => {
    boot([member('default', 'admin'), member('halcyon', 'member')]);
    const { router } = await open('/inbox', 'admin');
    const user = userEvent.setup();
    await user.click(button());
    await user.click(await screen.findByRole('menuitem', { name: /^Halcyon/ }));
    await waitFor(() => {
      expect(router.state.location.publicHref).toBe('/halcyon');
    });
  });

  it('opens and selects with the keyboard', async () => {
    boot([member('default', 'admin'), member('halcyon', 'member')]);
    const { router } = await open('/default/tasks', 'admin');
    const user = userEvent.setup();
    button().focus();
    await user.keyboard('{Enter}');
    await screen.findByRole('menu', { name: 'Projects' });
    await user.keyboard('{ArrowDown}{Enter}');
    await waitFor(() => {
      expect(router.state.location.publicHref).toMatch(/^\/(default|halcyon)\/tasks$/);
    });
    expect(await runAxe(document.body)).toEqual([]);
  });

  it('has no accessibility violations while open and shows no ids', async () => {
    boot([member('default', 'admin'), member('halcyon', 'member')]);
    await open('/default/tasks', 'admin');
    await userEvent.setup().click(button());
    const menu = await screen.findByRole('menu', { name: 'Projects' });
    expect(menu.textContent).not.toMatch(/019a0000/);
    expect(await runAxe(document.body)).toEqual([]);
  });
});
