import type { TaskQueryRequest } from '@wrapt/api-client/platform';
import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockBuiltinViews } from '@/mocks/tasks';
import { mockViews, resetMockViews, type MockView } from '@/mocks/views';
import {
  handlers,
  openTasks,
  queryBodies,
  seedTaskRows,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';
import { deferred } from '@/test/data-layer';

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
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
  resetMockViews();
  seedTaskRows(3);
  requests.length = 0;
});

function savedView(query: MockView['query'] = {}): MockView {
  const view: MockView = {
    id: '0192f3d0-0000-7000-8000-000000000001',
    collection: 'tasks',
    name: 'Demo follow-up',
    owner_id: MOCK_USERS[0]?.user.id ?? '',
    shared: false,
    rank: 0,
    version: 1,
    created_at: '2026-10-24T10:00:00Z',
    updated_at: '2026-10-24T10:00:00Z',
    query: {
      filter: { field: 'priority', op: 'eq', value: 'medium' },
      text: 'Task',
      group_by: { field: 'priority', per_group_limit: 100 },
      sort: [{ field: 'updated_at', dir: 'desc' }],
      ...query,
    },
    layout: {
      view: 'list',
      completed_window: '30d',
      include_suggested: true,
      base_view: 'all_open',
      properties: ['due', 'labels'],
    },
  };
  mockViews.items.set(view.id, view);
  return view;
}

async function saveCurrent(name: string) {
  const user = userEvent.setup();
  await waitFor(() => expect(screen.getByRole('button', { name: 'Saved views' })).toBeEnabled());
  await user.click(screen.getByRole('button', { name: 'Saved views' }));
  await user.click(await screen.findByRole('menuitem', { name: 'Save current view' }));
  const dialog = within(await screen.findByRole('dialog', { name: 'Save current view' }));
  await user.type(dialog.getByRole('textbox', { name: 'Name' }), name);
  await user.click(dialog.getByRole('button', { name: 'Save view' }));
  await waitFor(() => {
    expect(screen.queryByRole('dialog')).toBeNull();
  });
  const saved = [...mockViews.items.values()].find((view) => view.name === name);
  if (!saved) throw new Error('View was not saved');
  return saved;
}

describe('Tasks saved views (G1, D6, D21)', { timeout: 15_000 }, () => {
  it('restores decimal descending order from a saved URL and preserves it when resaving (M1)', async () => {
    const saved = savedView({ sort: [{ field: 'custom.expected_effect', dir: 'desc' }] });
    const { router } = await openTasks(`/tasks?saved=${saved.id}`, client, true);
    await waitFor(() => {
      expect(router.state.location.search.order).toBe('-custom.expected_effect');
    });
    await waitFor(() => {
      expect(
        requests.some((body) => JSON.stringify(body.sort) === JSON.stringify(saved.query.sort)),
      ).toBe(true);
    });
    const copy = await saveCurrent('Decimal effect order');
    expect(copy.query.sort).toEqual(saved.query.sort);
    expect(copy.layout).toEqual(saved.layout);
  });
  it('keeps a cleared saved filter empty after reloading the URL and preserves grouping and ordering', async () => {
    const saved = savedView();
    const first = await openTasks('/tasks', client, true);
    const user = userEvent.setup();
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Saved views' })).toBeEnabled();
    });
    await user.click(screen.getByRole('button', { name: 'Saved views' }));
    await user.click(await screen.findByRole('menuitem', { name: saved.name }));
    const input = await screen.findByRole('textbox', { name: 'Filter tasks' });
    await waitFor(() => expect(input).toHaveValue('priority:medium "Task"'));
    fireEvent.change(input, { target: { value: '' } });
    await waitFor(() => {
      expect(first.router.state.location.search.q).toBe('');
    });
    expect(await screen.findByText('Modified')).toBeVisible();
    const url = first.router.state.location.href;
    first.unmount();
    client.clear();

    const fresh = await openTasks(url, client, true);
    await screen.findByRole('grid', { name: 'Tasks' });
    expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toHaveValue('');
    expect(fresh.router.state.location.search).toMatchObject({
      saved: saved.id,
      q: '',
      view: 'list',
      group: 'priority',
      order: 'updated_at',
    });
    expect(new URL(url, location.origin).searchParams.get('q')).toBe('');
    expect(await screen.findByText('Modified')).toBeVisible();
    const copy = await saveCurrent('Cleared demo');
    expect(copy.query.filter).toBeUndefined();
    expect(copy.query.text).toBeUndefined();
    expect(copy.query.group_by).toEqual(saved.query.group_by);
    expect(copy.query.sort).toEqual(saved.query.sort);
    expect(copy.layout).toEqual(saved.layout);
  });

  it('saves the effective Suggested built-in options rather than global defaults', async () => {
    await openTasks('/tasks?builtin=suggested', client, true);
    const saved = await saveCurrent('Suggested follow-up');
    expect(saved.layout).toMatchObject({
      view: 'list',
      include_suggested: true,
      base_view: 'suggested',
    });
    expect(saved.query).not.toHaveProperty('group_by');
    expect(saved.query.sort).toEqual([
      { field: 'priority_rank', dir: 'asc' },
      { field: 'rank', dir: 'asc' },
    ]);
  });

  it('waits for the built-in definition before allowing a view to be saved', async () => {
    const first = await openTasks('/tasks', client, true);
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Saved views' })).toBeEnabled();
    });
    first.unmount();
    client.clear();
    const loaded = deferred<undefined>();
    server.use(
      http.get('/api/v1/tasks/views', async () => {
        await loaded.promise;
        return HttpResponse.json(mockBuiltinViews);
      }),
    );
    await openTasks('/tasks?builtin=suggested', client, true);
    try {
      expect(await screen.findByRole('button', { name: 'Saved views' })).toBeDisabled();
    } finally {
      await act(async () => {
        loaded.resolve(undefined);
        await loaded.promise;
      });
    }
    const saved = await saveCurrent('Loaded suggested');
    expect(saved.layout).toMatchObject({ view: 'list', include_suggested: true });
  });

  it('restores a valid multi-key saved ordering and an empty properties list without dropping them', async () => {
    const saved = savedView({
      sort: [
        { field: 'title', dir: 'desc' },
        { field: 'rank', dir: 'asc' },
      ],
    });
    saved.layout.properties = [];
    const { router } = await openTasks(`/tasks?saved=${saved.id}`, client, true);
    await waitFor(() => {
      expect(router.state.location.search.props).toBe('');
    });
    await waitFor(() => {
      expect(
        requests.some((body) => JSON.stringify(body.sort) === JSON.stringify(saved.query.sort)),
      ).toBe(true);
    });
    const copy = await saveCurrent('Custom order');
    expect(copy.query).toEqual(saved.query);
    expect(copy.layout).toEqual(saved.layout);
    expect(screen.queryByText('Modified')).toBeNull();
  });

  it.each([null, 'all_open'] as const)(
    'saves the current filter, free text, ordering, grouping and exact TaskViewLayout split with base %s',
    async (builtin) => {
      await openTasks(
        `/tasks?view=list&type=dev&owner=me&q=priority:medium%20%22Task%22&group=priority&order=updated_at&done=30d&suggested=1&props=due,labels${builtin ? `&builtin=${builtin}` : ''}`,
        client,
        true,
      );
      await screen.findByRole('grid', { name: 'Tasks' });
      const saved = await saveCurrent('My demo tasks');
      expect(saved.collection).toBe('tasks');
      expect(saved.query).toEqual({
        filter: {
          and: [
            { field: 'type', op: 'eq', value: 'dev' },
            { field: 'assignee', op: 'eq', value: '@me' },
            { field: 'priority', op: 'eq', value: 'medium' },
          ],
        },
        text: 'Task',
        sort: [{ field: 'updated_at', dir: 'desc' }],
        group_by: { field: 'priority', per_group_limit: 100 },
      });
      expect(saved.layout).toEqual({
        view: 'list',
        completed_window: '30d',
        include_suggested: true,
        base_view: builtin,
        properties: ['due', 'labels'],
      });
    },
  );

  it('restores a saved view on a fresh page and uses the URL for later edits, Modified and Reset', async () => {
    const saved = savedView();
    const { router } = await openTasks(`/tasks?saved=${saved.id}`, client, true);
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({
        saved: saved.id,
        q: 'priority:medium "Task"',
        view: 'list',
        group: 'priority',
        order: 'updated_at',
        done: '30d',
        suggested: 1,
        props: 'due,labels',
        builtin: 'all_open',
      });
    });
    expect(await screen.findByRole('textbox', { name: 'Filter tasks' })).toHaveValue(
      'priority:medium "Task"',
    );
    expect(screen.getByRole('button', { name: 'List' })).toHaveAttribute('aria-current', 'page');
    expect(screen.queryByText('Modified')).toBeNull();
    await waitFor(() => {
      expect(
        requests.some(
          (body) =>
            body.text === 'Task' &&
            body.group_by?.field === 'priority' &&
            body.sort?.[0]?.field === 'updated_at' &&
            body.completed_window === '30d' &&
            body.include_suggested === true &&
            JSON.stringify(body.filter).includes('medium'),
        ),
      ).toBe(true);
    });
    const input = screen.getByRole('textbox', { name: 'Filter tasks' });
    fireEvent.change(input, { target: { value: 'priority:high "other"' } });
    expect(await screen.findByText('Modified')).toBeVisible();
    await waitFor(() => {
      expect(router.state.location.search.q).toBe('priority:high "other"');
    });
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Reset' }));
    await waitFor(() => expect(input).toHaveValue('priority:medium "Task"'));
    expect(screen.queryByText('Modified')).toBeNull();
    expect((await saveCurrent('Same demo view')).query).toEqual(saved.query);
  });

  it('applies a menu selection, clears previous overrides and preserves URL edits on reload', async () => {
    const saved = savedView();
    const first = await openTasks('/tasks?type=ab&owner=none&q=old&order=manual', client, true);
    const user = userEvent.setup();
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Saved views' })).toBeEnabled();
    });
    await user.click(screen.getByRole('button', { name: 'Saved views' }));
    await user.click(await screen.findByRole('menuitem', { name: saved.name }));
    await waitFor(() => {
      expect(first.router.state.location.search.saved).toBe(saved.id);
    });
    expect(first.router.state.location.search.type).toBeUndefined();
    expect(first.router.state.location.search.owner).toBeUndefined();
    await waitFor(() =>
      expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toHaveValue(
        'priority:medium "Task"',
      ),
    );
    await act(() =>
      first.router.navigate({
        to: '/tasks',
        search: { ...first.router.state.location.search, done: '7d' },
      }),
    );
    expect(await screen.findByText('Modified')).toBeVisible();
    const url = first.router.state.location.href;
    first.unmount();
    client.clear();
    const fresh = await openTasks(url, client, true);
    await waitFor(() => {
      expect(fresh.router.state.location.search.done).toBe('7d');
    });
    expect(await screen.findByText('Modified')).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Reset' }));
    await waitFor(() => {
      expect(fresh.router.state.location.search.done).toBe('30d');
    });
  });

  it('keeps non-DSL Saved conditions fixed, restores text and saves the full view unchanged', async () => {
    const saved = savedView({
      filter: {
        or: [
          { field: 'assignee', op: 'is_null' },
          { field: 'labels', op: 'contains_any', value: ['Product'] },
        ],
      },
    });
    const { router } = await openTasks(`/tasks?saved=${saved.id}`, client, true);
    await userEvent.setup().click(await screen.findByRole('textbox', { name: 'Filter tasks' }));
    expect(await screen.findByText('Saved conditions')).toBeVisible();
    expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toHaveValue('"Task"');
    expect(screen.queryByRole('button', { name: /Remove Saved conditions/ })).toBeNull();
    await waitFor(() => {
      expect(
        requests.some(
          (body) =>
            body.text === 'Task' &&
            JSON.stringify(body.filter).includes('"or"') &&
            body.completed_window === '30d' &&
            body.include_suggested === true,
        ),
      ).toBe(true);
    });
    const copy = await saveCurrent('Structured demo');
    expect(copy.query).toEqual(saved.query);
    expect(copy.layout).toEqual(saved.layout);
    fireEvent.change(screen.getByRole('textbox', { name: 'Filter tasks' }), {
      target: { value: '"other"' },
    });
    expect(await screen.findByText('Modified')).toBeVisible();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Reset' }));
    await waitFor(() => {
      expect(router.state.location.search.q).toBe('"Task"');
    });
    await userEvent.setup().click(screen.getByRole('textbox', { name: 'Filter tasks' }));
    expect(screen.getByText('Saved conditions')).toBeVisible();
    expect(screen.queryByText('Modified')).toBeNull();
  });

  describe('views saved before the Project property was removed (PJ8d)', () => {
    const gone = '0192f3a0-0000-7000-8000-00000000e102';
    const mentionsProject = (body: TaskQueryRequest) =>
      JSON.stringify(body).includes('"project"') || body.group_by?.field === 'project';
    const projectView = (query: MockView['query']) =>
      savedView({ text: undefined, group_by: undefined, ...query });

    it('ignores a saved project condition: no project in the request, no Saved conditions', async () => {
      const saved = projectView({ filter: { field: 'project', op: 'eq', value: gone } });
      const { router } = await openTasks(`/tasks?saved=${saved.id}`, client, true);
      await screen.findByRole('grid', { name: 'Tasks' });
      expect(router.state.location.search).not.toHaveProperty('project');
      expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toHaveValue('');
      expect(screen.queryByText('Saved conditions')).toBeNull();
      expect(screen.queryByText('Modified')).toBeNull();
      expect(document.body).not.toHaveTextContent(gone);
      expect(requests.some(mentionsProject)).toBe(false);
    });

    it('keeps the other conditions of a saved view and re-saves it without the project', async () => {
      const saved = projectView({
        filter: {
          and: [
            { field: 'priority', op: 'eq', value: 'medium' },
            { field: 'project', op: 'in', value: [gone, '0192f3a0-0000-7000-8000-00000000e101'] },
          ],
        },
      });
      await openTasks(`/tasks?saved=${saved.id}`, client, true);
      await screen.findByRole('grid', { name: 'Tasks' });
      await waitFor(() => {
        expect(requests.some((body) => JSON.stringify(body.filter).includes('"priority"'))).toBe(
          true,
        );
      });
      expect(requests.some(mentionsProject)).toBe(false);
      const copy = await saveCurrent('Without the project');
      expect(copy.query.filter).toEqual({ field: 'priority', op: 'eq', value: 'medium' });
    });

    it('shows no grouping for a saved group by project', async () => {
      const saved = projectView({ group_by: { field: 'project', per_group_limit: 100 } });
      const { router } = await openTasks(`/tasks?saved=${saved.id}`, client, true);
      await screen.findByRole('grid', { name: 'Tasks' });
      await waitFor(() => {
        expect(router.state.location.search.group).toBe('none');
      });
      expect(requests.some(mentionsProject)).toBe(false);
      expect((await saveCurrent('Ungrouped')).query.group_by).toBeUndefined();
    });

    it('drops project from the saved property list', async () => {
      const saved = projectView({});
      saved.layout.properties = ['due', 'project'];
      const { router } = await openTasks(`/tasks?saved=${saved.id}`, client, true);
      await waitFor(() => {
        expect(router.state.location.search.props).toBe('due');
      });
    });
  });
});
