import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { seedTaskContext } from '@/test/tasks/seed-task-context';
import {
  handlers,
  mockTasks,
  openTasks,
  seedTaskRows,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';
import { runAxe } from '@/test/axe';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
  window.localStorage.clear();
  window.sessionStorage.clear();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
  seedTaskRows(3);
});

async function page(url = '/tasks/T-2') {
  const app = await openTasks(url, client, true);
  await screen.findByRole('button', { name: 'Edit description' });
  return { ...app, region: screen.getByRole('region', { name: /^Task T-/ }) };
}

describe('Task page header (TG2)', { timeout: 15_000 }, () => {
  it('shows the breadcrumb Tasks, key and title', async () => {
    const { region } = await page();
    const crumb = within(within(region).getByRole('navigation', { name: 'Breadcrumb' }));
    expect(crumb.getByRole('link', { name: 'Tasks' })).toHaveAttribute('href', '/tasks');
    expect(crumb.getByText('T-2')).toBeVisible();
    expect(crumb.getByText('Task 2')).toHaveAttribute('aria-current', 'page');
  });

  it('stars a task as a server favourite (per person) and remembers it after a reload', async () => {
    const user = userEvent.setup();
    const first = await page();
    await user.click(within(first.region).getByRole('button', { name: 'Star T-2' }));
    expect(await within(first.region).findByRole('button', { name: 'Unstar T-2' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(mockTasks.favourites).toEqual(['T-2']);
    expect(
      window.localStorage.getItem(`wrapt.tasks.starred.${MOCK_USERS[0]?.user.id ?? ''}`),
    ).toBeNull();
    first.unmount();
    stopTasksWorld();
    client = tasksWorld();
    mockTasks.favourites = ['T-2']; // the server keeps it; a new world starts from the seed
    const second = await page();
    expect(await within(second.region).findByRole('button', { name: 'Unstar T-2' })).toBeVisible();
    await user.click(within(second.region).getByRole('button', { name: 'Unstar T-2' }));
    await waitFor(() => {
      expect(mockTasks.favourites).toEqual([]);
    });
  });

  it('shows the same favourite state as the context menu', async () => {
    mockTasks.favourites = ['T-2'];
    const { region } = await page();
    expect(await within(region).findByRole('button', { name: 'Unstar T-2' })).toBeVisible();
  });

  it('keeps Delete, Copy key and Copy branch name in the "..." menu', async () => {
    const user = userEvent.setup();
    const { region } = await page();
    await user.click(within(region).getByRole('button', { name: 'Task actions' }));
    for (const name of ['Copy key', 'Copy branch name', 'Archive', 'Delete…'])
      expect(await screen.findByRole('menuitem', { name })).toBeVisible();
    expect(screen.queryByRole('menuitem', { name: 'Subscribe' })).toBeNull();
  });

  it('puts Subscribe in the Activity header', async () => {
    const { region } = await page();
    const activity = within(region.querySelector('#activity') as HTMLElement);
    expect(await activity.findByRole('button', { name: /^(Un)?[Ss]ubscribe$/ })).toBeVisible();
  });

  it('hides the position without a list context', async () => {
    const { region } = await page();
    expect(within(region).queryByRole('button', { name: 'Next task' })).toBeNull();
    expect(within(region).queryByText(/ \/ /)).toBeNull();
  });

  it('shows "n / total" with previous and next from the list it came from', async () => {
    const ctx = seedTaskContext({ keys: ['T-1', 'T-2', 'T-3'], layout: 'list', label: 'List' });
    const user = userEvent.setup();
    const { region, router } = await page(`/tasks/T-2?ctx=${ctx}`);
    expect(within(region).getByText('2 / 3')).toBeVisible();
    await user.click(within(region).getByRole('button', { name: 'Next task' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-3');
    });
    expect(router.state.location.search).toMatchObject({ ctx });
    await screen.findByRole('region', { name: 'Task T-3' });
    expect(screen.getByRole('button', { name: 'Next task' })).toBeDisabled();
    act(() => {
      router.history.back();
    });
  });

  it("carries the list context from the context menu's Open full page", async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?view=list', client, true);
    fireEvent.contextMenu(await screen.findByRole('link', { name: 'Task 1' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Open full page' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-1');
    });
    expect((router.state.location.search as { ctx?: string }).ctx).toEqual(expect.any(String));
    const region = await screen.findByRole('region', { name: 'Task T-1' });
    expect(await within(region).findByText('1 / 3')).toBeVisible();
  });

  it('carries the list context from a peek to its full page', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?view=list', client, true);
    await user.click(await screen.findByRole('link', { name: 'Task 2' }));
    const drawer = await screen.findByRole('dialog', { name: 'Task 2' });
    await user.click(within(drawer).getByRole('link', { name: 'Open full page' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-2');
    });
    const region = await screen.findByRole('region', { name: 'Task T-2' });
    expect(await within(region).findByText('2 / 3')).toBeVisible();
    await waitFor(() => {
      expect((router.state.location.search as { ctx?: string }).ctx).toEqual(expect.any(String));
    });
  });

  it('is two columns with a Properties sidebar and has no axe violations', async () => {
    const { region } = await page();
    expect(within(region).getByRole('heading', { name: 'Properties' })).toBeVisible();
    expect(within(region).getByRole('heading', { name: 'Links' })).toBeVisible();
    expect(await runAxe(region)).toEqual([]);
  });
});

describe('Peek has the same rail', { timeout: 15_000 }, () => {
  it('puts the rail beside the work, with no breadcrumb bar of the page', async () => {
    await openTasks('/tasks?peek=T-1', client, true);
    const drawer = await screen.findByRole('dialog', { name: 'Task 1' });
    const panel = await within(drawer).findByRole('region', { name: 'Task T-1' });
    await within(panel).findByRole('button', { name: 'Edit description' });
    expect(within(panel).queryByRole('navigation', { name: 'Breadcrumb' })).toBeNull();
    expect(within(panel).getByRole('heading', { name: 'Properties' })).toBeVisible();
    expect(within(panel).queryByRole('button', { name: /^Star / })).toBeNull();
    const properties = within(panel).getByLabelText('Task properties');
    const rail = panel.querySelector('[data-slot="task-rail"]');
    expect(rail).toContainElement(properties);
    expect(rail).not.toContainElement(panel.querySelector('#description'));
    expect(mockTasks.items.get('T-1')).toBeDefined();
  });
});

describe('Links', { timeout: 15_000 }, () => {
  it('has the "+" menu, and leaves starting a thread to the agent box', async () => {
    const user = userEvent.setup();
    const { region } = await page('/tasks/T-1');
    const links = within(region.querySelector('#resources') as HTMLElement);
    await user.click(links.getByRole('button', { name: 'Add link' }));
    for (const name of ['Link pull request', 'Attach file', 'Add relation'])
      expect(await screen.findByRole('menuitem', { name })).toBeVisible();
    expect(screen.getAllByRole('menuitem')).toHaveLength(3);
  });

  it('lists pull requests in the rail and keeps the drop zone for files with the work', async () => {
    mockTasks.codeLinks.set('T-1', [
      {
        id: 'p1',
        kind: 'pr',
        provider: 'github',
        repository: { id: 1, full_name: 'acme-example/app' },
        number: 7,
        branch: null,
        url: 'https://github.com/acme-example/app/pull/7',
        title: 'Fictional change',
        state: 'open',
        closing: true,
        source: 'api',
        author: { login: 'sam-example', user: null },
        created_at: '2026-10-24T10:00:00Z',
        updated_at: '2026-10-24T10:00:00Z',
      },
    ]);
    const { region } = await page('/tasks/T-1');
    const resources = within(region.querySelector('#resources') as HTMLElement);
    expect(await resources.findByRole('link', { name: /#7/ })).toBeVisible();
    expect(resources.queryByRole('group', { name: 'Attachments drop zone' })).toBeNull();
    expect(
      within(region).getByRole('group', { name: 'Attachments drop zone' }),
    ).toBeInTheDocument();
    expect(region.querySelector('#pull-requests')?.closest('#resources')).not.toBeNull();
  });

  it('offers Add relation from the menu', async () => {
    const user = userEvent.setup();
    const { region } = await page('/tasks/T-1');
    await user.click(within(region).getByRole('button', { name: 'Add link' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Add relation' }));
    expect(await screen.findByRole('dialog', { name: 'Add relation' })).toBeVisible();
  });
});
