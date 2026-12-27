import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { getDataLayer } from '@/data/current';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import {
  handlers,
  mockTasks,
  openTasks,
  queryBodies,
  seedTaskRows,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';
import type { TaskQueryRequest } from '@wrapt/api-client/platform';
import { mockState } from '@/mocks/state';
import { MOCK_USERS } from '@/mocks/fixtures';

const server = setupServer(...handlers);
const requests: TaskQueryRequest[] = [];
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  server.events.on('request:start', ({ request }) => {
    queryBodies(requests)(request);
  });
});
afterAll(() => {
  server.close();
});
afterEach(stopTasksWorld);
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
  requests.length = 0;
  seedTaskRows(2);
});
async function select(label: string, choice: string) {
  const user = userEvent.setup();
  await user.click(await screen.findByRole('combobox', { name: label }));
  await user.click(await screen.findByRole('option', { name: choice }, { timeout: 8000 }));
}

/** The directory loads lazily; open the select only once its people are cached. */
async function directoryLoaded() {
  await waitFor(
    () => {
      expect(
        getDataLayer().queryClient.getQueryData(['shell', 'aux', 'people', { all: true }]),
      ).toBeDefined();
    },
    { timeout: 8000 },
  );
}

// Integration tests render the lazy screens in jsdom; the shared machine can be slow.
describe('Tasks filters, Display and views (B4)', { timeout: 15_000 }, () => {
  it('keeps explicit layout overrides of a built-in view when they match the global defaults', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?builtin=recently_completed', client);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Display' })).toBeEnabled();
    });
    await user.click(await screen.findByRole('button', { name: 'Display' }));
    await select('Completed tasks', '14 days');
    await waitFor(() => {
      expect(
        requests.some(
          (body) => body.completed_window === '14d' && body.view === 'recently_completed',
        ),
      ).toBe(true);
    });
    expect(router.state.location.search.done).toBe('14d');
    await user.keyboard('{Escape}');
    await user.click(screen.getByRole('button', { name: 'Board' }));
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Board' })).toHaveAttribute('aria-current', 'page');
    });
    expect(router.state.location.search.view).toBe('board');
  });
  it('round-trips DSL, editable chips and URL, retaining the last valid query on an error', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client);
    const input = await screen.findByRole('textbox', { name: 'Filter tasks' });
    await user.type(input, 'priority:medium');
    await waitFor(() => {
      expect(router.state.location.search.q).toBe('priority:medium');
    });
    await user.click(screen.getByRole('button', { name: 'Edit priority:medium' }));
    const edit = screen.getByRole('textbox', { name: 'Edit filter' });
    await user.clear(edit);
    await user.type(edit, 'priority:high{Enter}');
    await waitFor(() => expect(input).toHaveValue('priority:high'));
    await user.click(screen.getByRole('button', { name: 'Remove priority:high' }));
    await waitFor(() => {
      expect(router.state.location.search.q).toBeUndefined();
    });
    await user.type(input, 'status:todo');
    await waitFor(() => {
      expect(router.state.location.search.q).toBe('status:todo');
    });
    await user.type(input, ' priority:');
    expect(await screen.findByText(/empty value.*position/i)).toBeInTheDocument();
    expect(router.state.location.search.q).toBe('status:todo');
    expect(screen.getByRole('region', { name: 'To do' })).toHaveTextContent('Task 1');
  }, 15_000);

  it('writes type and owner with the type chips and assignee select', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client);
    await user.click(await screen.findByRole('button', { name: /^Development/ }));
    await waitFor(() => {
      expect(router.state.location.search.type).toBe('dev');
    });
    await select('Assignee', 'Me');
    await waitFor(() => {
      expect(router.state.location.search.owner).toBe('me');
    });
    await select('Assignee', 'Unassigned');
    await waitFor(() => {
      expect(router.state.location.search.owner).toBe('none');
    });
    await select('Assignee', 'Everyone');
    await waitFor(() => {
      expect(router.state.location.search.owner).toBeUndefined();
    });
  });

  it('lists the directory people in the Assignee select and filters by the chosen person (F3-5)', async () => {
    const tom = MOCK_USERS[1]?.user;
    if (!tom) throw new Error('Missing directory fixture');
    const { router } = await openTasks('/tasks', client, true);
    await directoryLoaded();
    await select('Assignee', tom.display_name);
    await waitFor(() => {
      expect(router.state.location.search.owner).toBe(tom.id);
    });
    await waitFor(() => {
      expect(
        requests.some((body) =>
          JSON.stringify(body.filter ?? null).includes(
            JSON.stringify({ field: 'assignee', op: 'eq', value: tom.id }),
          ),
        ),
      ).toBe(true);
    });
  });

  it('offers every directory person, across pages, from the shared purged directory query (F3-5)', async () => {
    const person = (n: number, name: string) => ({
      id: `0192f3a0-0000-7000-8000-0000000f${String(n).padStart(4, '0')}`,
      handle: `@p${String(n)}`,
      display_name: name,
      avatar_url: null,
      active: true,
    });
    server.use(
      http.get('/api/v1/users', ({ request }) => {
        const second = new URL(request.url).searchParams.has('cursor');
        return HttpResponse.json(
          second
            ? { items: [person(2, 'Zed Zephyr')], next_cursor: null }
            : { items: [person(1, 'Ada Early')], next_cursor: 'page-2' },
        );
      }),
    );
    await openTasks('/tasks', client, true);
    await directoryLoaded();
    const user = userEvent.setup();
    await user.click(await screen.findByRole('combobox', { name: 'Assignee' }));
    expect(
      await screen.findByRole('option', { name: 'Zed Zephyr' }, { timeout: 8000 }),
    ).toBeVisible();
    expect(screen.getByRole('option', { name: 'Ada Early' })).toBeVisible();
    // ADR-0021: the names live under the shell's purged people key, not a module copy.
    const keys = getDataLayer()
      .queryClient.getQueryCache()
      .getAll()
      .map((query) => query.queryKey);
    expect(keys.some((key) => key[2] === 'assignee-people')).toBe(false);
    expect(keys.some((key) => key[0] === 'shell' && key[1] === 'aux' && key[2] === 'people')).toBe(
      true,
    );
    server.resetHandlers();
  });

  it('keeps layout controls in the view bar and writes the URL without moving heading focus', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client);
    const heading = await screen.findByRole('heading', { name: 'Tasks', level: 1 });
    await user.click(screen.getByRole('button', { name: 'List' }));
    await waitFor(() => {
      expect(router.state.location.search.view).toBe('list');
    });
    expect(screen.getByRole('button', { name: 'List' })).toHaveAttribute('aria-current', 'page');
    expect(heading).not.toHaveFocus();
    await user.click(screen.getByRole('button', { name: 'Board' }));
    await waitFor(() => {
      expect(router.state.location.search.view).toBeUndefined();
    });
  });

  it('Display writes grouping, ordering, completed windows and properties', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?view=list', client);
    await user.click(await screen.findByRole('button', { name: 'Display' }));
    await select('Group by', 'Priority');
    await select('Order by', 'Manual');
    for (const [choice, value] of [
      ['1 day', '1d'],
      ['7 days', '7d'],
      ['14 days', undefined],
      ['30 days', '30d'],
      ['All', 'all'],
    ] as const) {
      await select('Completed tasks', choice);
      await waitFor(() => {
        expect(router.state.location.search.done).toBe(value);
      });
      await waitFor(() => {
        expect(
          requests.some(
            (body) =>
              body.completed_window === (value ?? '14d') && body.group_by?.field === 'priority',
          ),
        ).toBe(true);
      });
    }
    await user.click(screen.getByRole('checkbox', { name: 'Due date' }));
    await waitFor(() => {
      expect(router.state.location.search.props).toBe('priority,type,labels,assignee');
    });
    expect(router.state.location.search).toMatchObject({ group: 'priority', order: 'manual' });
  });

  it('uses every built-in view and Suggested is a flat list with its count', async () => {
    const { router } = await openTasks('/tasks', client);
    for (const [name, id] of [
      ['Assigned', 'my_assigned'],
      ['Created', 'my_created'],
      ['Subscribed', 'my_subscribed'],
      ['Blocked', 'blocked'],
      ['Recently completed', 'recently_completed'],
      ['Canceled', 'canceled'],
      ['Archived', 'archived'],
      ['Suggested (0)', 'suggested'],
      ['All open', 'all_open'],
      ['All tasks', undefined],
    ] as const) {
      await select('View', name);
      await waitFor(() => {
        expect(router.state.location.search.builtin).toBe(id);
      });
    }
    expect(requests.some((body) => body.limit === 25 && body.include_suggested === true)).toBe(
      true,
    );
  });

  it('resolves Overdue in the viewer’s local date', async () => {
    const zone = 'Pacific/Kiritimati';
    mockState.preferences.time_zone = zone;
    const date = new Intl.DateTimeFormat('en-CA', {
      timeZone: zone,
      year: 'numeric',
      month: '2-digit',
      day: '2-digit',
    }).format(new Date());
    const yesterday = new Date(`${date}T12:00:00Z`);
    yesterday.setUTCDate(yesterday.getUTCDate() - 1);
    const first = mockTasks.items.get('T-1');
    const second = mockTasks.items.get('T-2');
    if (!first || !second) throw new Error('Missing task fixtures');
    first.due_date = yesterday.toISOString().slice(0, 10);
    second.due_date = date;
    await openTasks('/tasks', client);
    await select('View', 'Overdue');
    await waitFor(() => {
      expect(requests.some((body) => body.view === 'overdue' && body.filter === undefined)).toBe(
        true,
      );
      expect(screen.queryByRole('link', { name: 'Task 2' })).not.toBeInTheDocument();
    });
    expect(screen.getByRole('link', { name: 'Task 1' })).toBeInTheDocument();
    expect(requests.every((body) => !JSON.stringify(body).includes('"relative"'))).toBe(true);
  });
});

describe('Tasks without the Project property (PJ8d)', { timeout: 15_000 }, () => {
  const gone = '0192f3a0-0000-7000-8000-00000000ffff';
  const mentionsProject = (body: TaskQueryRequest) =>
    JSON.stringify(body).includes('"project"') || body.group_by?.field === 'project';

  it('has no Project select in the toolbar and no Project in the Display menu', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?view=list', client);
    expect(await screen.findByRole('combobox', { name: 'Assignee' })).toBeVisible();
    expect(screen.queryByRole('combobox', { name: 'Project' })).toBeNull();
    await user.click(await screen.findByRole('button', { name: 'Display' }));
    expect(await screen.findByRole('checkbox', { name: 'Priority' })).toBeVisible();
    expect(screen.queryByRole('checkbox', { name: 'Project' })).toBeNull();
    await user.click(await screen.findByRole('combobox', { name: 'Group by' }));
    expect(await screen.findByRole('option', { name: 'Parent' })).toBeVisible();
    expect(screen.queryByRole('option', { name: 'Project' })).toBeNull();
  });

  it('drops a legacy project URL param and sends no project filter', async () => {
    await openTasks(`/tasks?project=${gone}`, client);
    expect(await screen.findByRole('link', { name: 'Task 1' })).toBeInTheDocument();
    expect(requests.some(mentionsProject)).toBe(false);
  });

  it('falls back to the default grouping for a legacy group=project URL', async () => {
    const { router } = await openTasks('/tasks?view=list&group=project', client);
    expect(await screen.findByRole('link', { name: 'Task 1' })).toBeInTheDocument();
    expect(router.state.location.search.group).not.toBe('project');
    expect(requests.some(mentionsProject)).toBe(false);
  });

  it('shows no project chip on cards or rows', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks', client);
    await screen.findByRole('group', { name: /^T-1 / });
    expect(document.querySelector('[title="Project"]')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'List' }));
    await screen.findByRole('link', { name: 'Task 1' });
    expect(document.querySelector('[title="Project"]')).toBeNull();
  });
});
