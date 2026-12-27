import { act, screen, waitFor, within } from '@testing-library/react';
import { entityKey } from '@wrapt/api-client/query';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { subscribedTopics, wsHandlers } from '@/mocks/realtime';
import { currentMockSession } from '@/mocks/state';
import { runAxe } from '@/test/axe';
import {
  handlers,
  mockTasks,
  openTasks,
  seedTaskRows,
  startTasksRealtime,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

const server = setupServer(...handlers, ...wsHandlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

async function remote(path: string, body?: unknown, method = 'POST') {
  const response = await fetch(new URL(`/api/v1${path}`, location.origin), {
    method,
    headers: {
      'Content-Type': 'application/json',
      'X-CSRF-Token': currentMockSession()?.csrfToken ?? '',
      'Idempotency-Key': crypto.randomUUID(),
    },
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
  });
  expect(response.ok).toBe(true);
  return response;
}
async function ready(live = false) {
  if (live) startTasksRealtime();
  await openTasks('/tasks/T-1', client);
  const panel = await screen.findByRole('region', { name: 'Task T-1' });
  await within(panel).findByRole('button', { name: 'Edit description' });
  if (live)
    await waitFor(() => {
      expect(subscribedTopics()).toContain('collection:tasks');
    });
  return panel;
}
function children(total = 5, done = 3) {
  seedTaskRows(total + 1);
  for (let n = 2; n <= total + 1; n++)
    Object.assign(mockTasks.items.get(`T-${String(n)}`) ?? {}, {
      parent: 'T-1',
      status: n <= done + 1 ? 'done' : 'todo',
      completed_at: n <= done + 1 ? new Date().toISOString() : null,
    });
}

describe('Sub-tasks and live aggregates (C4, D2)', { timeout: 15_000 }, () => {
  it('shows server progress and adds an existing task with a parent patch', async () => {
    children();
    Object.assign(mockTasks.items.get('T-6') ?? {}, { parent: null });
    const panel = await ready();
    const section = within(panel.querySelector('#sub-tasks') as HTMLElement);
    expect(await section.findByText('3/4 done')).toBeVisible();
    await userEvent.setup().click(section.getByRole('button', { name: 'Add sub-tasks' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add existing sub-task' }));
    await userEvent.setup().type(dialog.getByRole('textbox', { name: 'Find task' }), 'Task 6');
    await userEvent.setup().click(await dialog.findByRole('button', { name: 'T-6 Task 6' }));
    await userEvent.setup().click(dialog.getByRole('button', { name: 'Add sub-task' }));
    expect(await section.findByText('3/5 done')).toBeVisible();
    expect(mockTasks.writes.find((w) => w.method === 'PATCH')?.body).toEqual({ parent: 'T-1' });
    expect(await runAxe(panel)).toEqual([]);
  });

  it('cuts a long list to four rows, open ones first, and shows the rest on request', async () => {
    children(7, 4);
    const panel = await ready();
    const section = within(panel.querySelector('#sub-tasks') as HTMLElement);
    const keys = async () =>
      (await section.findAllByRole('listitem')).map((row) => /T-\d+$/.exec(row.textContent)?.[0]);
    expect(await keys()).toEqual(['T-6', 'T-7', 'T-8', 'T-2']);
    const more = section.getByRole('button', { name: 'Show 3 more' });
    await userEvent.setup().click(more);
    expect(await keys()).toEqual(['T-2', 'T-3', 'T-4', 'T-5', 'T-6', 'T-7', 'T-8']);
    expect(section.queryByRole('button', { name: /^Show/ })).toBeNull();
  });

  it('updates progress when another client completes and archives a child without changing the parent version', async () => {
    children();
    const panel = await ready(true);
    const section = within(panel.querySelector('#sub-tasks') as HTMLElement);
    expect(await section.findByText('3/5 done')).toBeVisible();
    const version = mockTasks.items.get('T-1')?.version;
    await act(() => remote('/tasks/T-5', { status: 'done' }, 'PATCH'));
    expect(await section.findByText('4/5 done')).toBeVisible();
    await act(() => remote('/tasks/T-5:archive'));
    await waitFor(() => {
      expect(section.queryByText('Task 5')).toBeNull();
    });
    expect(section.getByText('4/5 done')).toBeVisible();
    expect(mockTasks.items.get('T-1')?.version).toBe(version);
  });

  it('keeps authoritative progress beyond 50 children, and Show more reads every page', async () => {
    children(55, 53);
    const panel = await ready(true);
    const section = within(panel.querySelector('#sub-tasks') as HTMLElement);
    expect(await section.findByText('53/55 done')).toBeVisible();
    expect(await section.findByRole('list', { name: 'Sub-tasks' })).toBeVisible();
    expect(section.getAllByRole('listitem')).toHaveLength(4);
    await userEvent.setup().click(section.getByRole('button', { name: 'Show 51 more' }));
    await waitFor(() => {
      expect(section.getAllByRole('listitem')).toHaveLength(55);
    });
    await act(() => remote('/tasks/T-56', { status: 'done' }, 'PATCH'));
    expect(await section.findByText('54/55 done')).toBeVisible();
  });
});

describe('Relations and source (C4, D2)', { timeout: 15_000 }, () => {
  it.each([
    ['blocks', 'Blocks', 'Blocked by'],
    ['duplicate_of', 'Duplicate of', 'Duplicate of'],
    ['relates_to', 'Related', 'Related'],
  ] as const)(
    'removes an incoming %s through its source and updates both task pages',
    async (kind, outgoing, incoming) => {
      seedTaskRows(2);
      await remote('/tasks/T-1/relations', { kind, target: 'T-2' });
      const relation = [...mockTasks.relations.values()][0];
      if (!relation) throw new Error('Missing relation fixture');
      const { router } = await openTasks('/tasks/T-1', client);
      const source = await screen.findByRole('region', { name: 'Task T-1' });
      await within(source).findByRole('group', { name: outgoing });
      await within(source).findByRole('button', { name: 'Edit description' });
      await act(() => router.navigate({ to: '/tasks/$key', params: { key: 'T-2' } }));
      const target = await screen.findByRole('region', { name: 'Task T-2' });
      const group = await within(target).findByRole('group', { name: incoming });
      await userEvent
        .setup()
        .click(within(group).getByRole('button', { name: 'Remove relation with T-1' }));
      await waitFor(() => {
        expect(mockTasks.relations.size).toBe(0);
        expect(within(target).queryByRole('group', { name: incoming })).toBeNull();
      });
      expect(mockTasks.writes.find((write) => write.method === 'DELETE')?.path).toBe(
        `/api/v1/tasks/T-1/relations/${relation.id}`,
      );
      // The row loaded T-1 for its title, so the removal refreshes it there and then.
      await waitFor(() => {
        expect(client.getQueryData(entityKey('tasks', 'T-1'))).toMatchObject({
          version: mockTasks.items.get('T-1')?.version,
        });
      });
      if (kind === 'blocks') expect(within(target).queryByText('Blocked')).toBeNull();
      expect(
        within(within(target).getByRole('region', { name: 'Relations' })).queryByRole('alert'),
      ).toBeNull();

      await act(() => router.navigate({ to: '/tasks/$key', params: { key: 'T-1' } }));
      const refreshedSource = await screen.findByRole('region', { name: 'Task T-1' });
      await waitFor(() => {
        expect(
          within(refreshedSource).queryByRole('status', { name: 'Loading relations' }),
        ).toBeNull();
      });
      expect(within(refreshedSource).queryByRole('group', { name: outgoing })).toBeNull();
      expect(client.getQueryData(entityKey('tasks', 'T-1'))).toMatchObject({
        version: mockTasks.items.get('T-1')?.version,
      });
    },
  );

  it('groups outgoing blocks, incoming blockers, related and duplicate relations using the other endpoint', async () => {
    const at = new Date().toISOString();
    const relations = [
      { id: 'out', from: 'T-1', to: 'T-3', kind: 'blocks' as const },
      { id: 'related', from: 'T-4', to: 'T-1', kind: 'relates_to' as const },
      { id: 'duplicate', from: 'T-1', to: 'T-5', kind: 'duplicate_of' as const },
    ];
    for (const relation of relations)
      mockTasks.relations.set(relation.id, { ...relation, created_at: at, created_by: 'person-1' });
    await ready();
    for (const [label, key] of [
      ['Blocks', 'T-3'],
      ['Blocked by', 'T-2'],
      ['Related', 'T-4'],
      ['Duplicate of', 'T-5'],
    ] as const) {
      const group = await screen.findByRole('group', { name: label });
      expect(
        within(group).getByRole('link', { name: new RegExp(`${label} · ${key}`) }),
      ).toBeVisible();
    }
  });

  it('adds and removes an incoming blocker live while the page is open; only the from task changes version', async () => {
    mockTasks.relations.clear();
    const panel = await ready(true);
    const version = mockTasks.items.get('T-1')?.version;
    expect(within(panel).queryByText('Blocked')).toBeNull();
    const response = await act(() =>
      remote('/tasks/T-2/relations', { kind: 'blocks', target: 'T-1' }),
    );
    const relation = (await response.json()) as { id: string };
    expect(await within(panel).findByText('Blocked')).toBeVisible();
    expect(
      within(await screen.findByRole('group', { name: 'Blocked by' })).getByRole('link', {
        name: /Blocked by · T-2/,
      }),
    ).toBeVisible();
    await act(() => remote(`/tasks/T-2/relations/${relation.id}`, undefined, 'DELETE'));
    await waitFor(() => {
      expect(within(panel).queryByText('Blocked')).toBeNull();
      expect(screen.queryByRole('group', { name: 'Blocked by' })).toBeNull();
    });
    expect(mockTasks.items.get('T-1')?.version).toBe(version);
  });

  it('clears and restores Blocked when another client completes and reopens the blocker', async () => {
    const panel = await ready(true);
    expect(within(panel).getByText('Blocked')).toBeVisible();
    await act(() => remote('/tasks/T-2', { status: 'done' }, 'PATCH'));
    await waitFor(() => {
      expect(within(panel).queryByText('Blocked')).toBeNull();
    });
    await act(() => remote('/tasks/T-2', { status: 'todo' }, 'PATCH'));
    expect(await within(panel).findByText('Blocked')).toBeVisible();
  });

  it('adds a duplicate relation through the shared picker and shows Canceled after refetch', async () => {
    seedTaskRows(2);
    await ready();
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Add link' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Add relation' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Add relation' }));
    await user.click(dialog.getByRole('combobox', { name: 'Relation kind' }));
    await user.click(await screen.findByRole('option', { name: 'Duplicate of' }));
    await user.click(await dialog.findByRole('button', { name: 'T-2 Task 2' }));
    await user.click(dialog.getByRole('button', { name: 'Add relation' }));
    expect(await screen.findByRole('button', { name: 'Set status: Canceled' })).toBeVisible();
    const group = await screen.findByRole('group', { name: 'Duplicate of' });
    await user.click(within(group).getByRole('button', { name: 'Remove relation with T-2' }));
    await waitFor(() => {
      expect(mockTasks.relations.size).toBe(0);
    });
    expect(mockTasks.writes.find((w) => w.path.endsWith('/relations'))?.body).toEqual({
      kind: 'duplicate_of',
      target: 'T-2',
    });
  });

  it('removes an incoming relation locally and refreshes the blocked marker', async () => {
    const panel = await ready();
    const group = await screen.findByRole('group', { name: 'Blocked by' });
    await userEvent
      .setup()
      .click(within(group).getByRole('button', { name: 'Remove relation with T-2' }));
    await waitFor(() => {
      expect(within(panel).queryByText('Blocked')).toBeNull();
    });
    expect(mockTasks.relations.size).toBe(0);
  });

  it('renders where the task came from, with its anchor and excerpt', async () => {
    Object.assign(mockTasks.items.get('T-1') ?? {}, {
      source: {
        ref: 'M-41',
        anchor: '@01:40',
        excerpt: 'Review the fictional launch.',
        meta: null,
      },
    });
    const panel = await ready();
    const source = within(panel.querySelector('#came-from') as HTMLElement);
    const link = source.getByRole('link', { name: 'Came from M-41@01:40' });
    expect(link).toHaveAttribute('data-ref', 'M-41@01:40');
    expect(source.getByText('Review the fictional launch.')).toBeVisible();
  });

  it('shows no "came from" row for a manually created task', async () => {
    const panel = await ready();
    expect(panel.querySelector('#came-from')).toBeNull();
    expect(within(panel).queryByText('Created manually')).toBeNull();
  });
});
