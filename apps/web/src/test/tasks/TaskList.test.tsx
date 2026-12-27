import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import {
  handlers,
  mockTasks,
  openTaskMenu,
  openTasks,
  seedTaskRows,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  server.events.removeAllListeners();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

describe('Quick-add retries (B6)', { timeout: 15_000 }, () => {
  it('retries the same submission with its original title and key, then preserves a newer draft', async () => {
    seedTaskRows(2);
    const defaults = client.getDefaultOptions();
    client.setDefaultOptions({ ...defaults, mutations: { ...defaults.mutations, retry: false } });
    mockTasks.failWrites = { status: 503, times: 1 };
    const user = userEvent.setup();
    await openTasks('/tasks?view=list', client);
    await user.click(await screen.findByRole('button', { name: 'New task in To do' }));
    const input = await screen.findByRole('textbox', { name: 'Quick add in To do' });
    await user.type(input, 'Original task{Enter}');
    await screen.findByRole('alert');
    await user.type(input, ' revised');
    await user.click(screen.getByRole('button', { name: 'Retry adding task' }));
    await screen.findByRole('link', { name: 'Original task' });
    expect(mockTasks.writes).toHaveLength(2);
    const [first, retry] = mockTasks.writes;
    expect(retry?.body).toEqual(first?.body);
    expect(retry?.idempotencyKey).toBe(first?.idempotencyKey);
    expect(input).toHaveValue('Original task revised');
    expect(input).toHaveFocus();
  });
});

// Integration tests render the lazy screens in jsdom; the shared machine can be slow.
describe('Task list (B3)', { timeout: 15_000 }, () => {
  it('shows another person’s directory name in an assignee group header and quick-add label', async () => {
    seedTaskRows(2, { assignee_id: '0192f3a0-0000-7000-8000-000000000002' });
    await openTasks('/tasks?view=list&group=assignee', client, true);
    const list = await screen.findByRole('region', { name: 'Task list' });
    expect(await within(list).findByRole('heading', { name: 'Tom Becker 2' })).toBeInTheDocument();
    expect(
      within(list).getByRole('button', { name: 'New task in Tom Becker' }),
    ).toBeInTheDocument();
    expect(list).not.toHaveTextContent('Assigned');
    expect(list).not.toHaveTextContent('0192f3a0-0000-7000-8000-000000000002');
  });
  it('resolves several parent group titles in one batch with an empty cache and parents outside the list (M3)', async () => {
    seedTaskRows(4);
    for (const [child, parent] of [
      ['T-3', 'T-1'],
      ['T-4', 'T-2'],
    ]) {
      const row = mockTasks.items.get(child ?? '');
      if (!row) throw new Error('Missing child fixture');
      row.parent = parent ?? null;
      row.title = 'Child task';
    }
    const batches: string[] = [];
    server.events.on('request:start', ({ request }) => {
      const url = new URL(request.url);
      if (url.pathname === '/api/v1/refs:resolve') batches.push(url.searchParams.get('refs') ?? '');
    });
    expect(client.getQueryCache().getAll()).toHaveLength(0);
    await openTasks('/tasks?view=list&group=parent&q=title:Child', client);
    const list = await screen.findByRole('region', { name: 'Task list' });
    await within(list).findByRole('heading', { name: 'T-1 · Task 1 1' });
    expect(within(list).getByRole('heading', { name: 'T-2 · Task 2 1' })).toBeInTheDocument();
    expect(list.querySelectorAll('[data-task-key]')).toHaveLength(2);
    expect(batches).toEqual(['T-1,T-2']);
  });
  it.each(['unavailable', 'restricted'])(
    'keeps only the parent key when the batch reports %s (M3)',
    async (state) => {
      seedTaskRows(2);
      const child = mockTasks.items.get('T-2');
      if (!child) throw new Error('Missing child fixture');
      child.parent = 'T-1';
      child.title = 'Child task';
      server.use(
        http.get('/api/v1/refs\\:resolve', () =>
          HttpResponse.json({
            items: [
              {
                ref: 'T-1',
                state,
                title: state === 'restricted' ? 'Private title must never appear' : null,
              },
            ],
          }),
        ),
      );
      await openTasks('/tasks?view=list&group=parent&q=title:Child', client);
      const list = await screen.findByRole('region', { name: 'Task list' });
      expect(within(list).getByRole('heading', { name: 'T-1 1' })).toBeInTheDocument();
      await waitFor(() => {
        expect(client.isFetching()).toBe(0);
      });
      expect(within(list).getByRole('heading', { name: 'T-1 1' })).toBeInTheDocument();
      expect(list).not.toHaveTextContent('Private title must never appear');
    },
  );
  it.each([
    ['status', 'To do'],
    ['assignee', 'Maya Lind'],
    ['priority', 'Medium'],
    ['type', 'Development'],
    ['none', 'Tasks'],
  ])('groups by %s, labels counts and renders rows', async (group, label) => {
    seedTaskRows(2);
    await openTasks(`/tasks?view=list&group=${group}`, client);
    const list = await screen.findByRole('region', { name: 'Task list' });
    expect(within(list).getByRole('heading', { name: `${label} 2` })).toBeInTheDocument();
    expect(list.querySelectorAll('[data-task-key]')).toHaveLength(2);
    expect(list).toHaveTextContent('T-1');
    expect(list).toHaveTextContent('Development');
    expect(within(list).getByRole('heading').parentElement).toHaveClass(
      'sticky',
      'top-0',
      'h-9',
      'border-b',
      'bg-sunken',
      'px-6',
    );
    expect(screen.queryByRole('textbox', { name: /Quick add in/ })).toBeNull();
    expect(within(list).getByRole('button', { name: `New task in ${label}` })).toBeInTheDocument();
  });

  it.each([
    ['status', { status: 'todo' }],
    ['assignee', { assignee_id: '0192f3a0-0000-7000-8000-000000000001' }],
    ['priority', { priority: 'medium' }],
    ['type', { type: 'dev' }],
    ['none', {}],
  ])('quick-add uses the %s group value and keeps focus', async (group, prefill) => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks(`/tasks?view=list&group=${group}`, client);
    const plus = await screen.findByRole('button', { name: /New task in/ });
    expect(screen.queryByRole('textbox', { name: /Quick add in/ })).toBeNull();
    await user.click(plus);
    const input = await screen.findByRole('textbox', { name: /Quick add in/ });
    expect(input).toHaveFocus();
    await user.type(input, 'Another task{Enter}');
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    expect(mockTasks.writes[0]?.body).toEqual({ title: 'Another task', ...prefill });
    await waitFor(() => expect(input).toHaveValue(''));
    expect(input).toHaveFocus();
    expect(mockTasks.writes[0]?.idempotencyKey).toMatch(/^[0-9A-HJKMNP-TV-Z]{26}$/);
  });

  it('opens the active row menu from keyboard focus on the grid row and closes quick-add with Escape', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks('/tasks?view=list', client);
    const row = (await screen.findByRole('link', { name: 'Task 1' })).closest('[role=row]');
    if (!(row instanceof HTMLElement)) throw new Error('Missing row');
    row.focus();
    await user.keyboard('{Shift>}{F10}{/Shift}');
    expect(await screen.findByRole('menuitem', { name: 'Copy' })).toBeInTheDocument();
    await user.keyboard('{Escape}');
    const plus = screen.getByRole('button', { name: 'New task in To do' });
    await user.click(plus);
    expect(await screen.findByRole('textbox', { name: /Quick add in/ })).toHaveFocus();
    await user.keyboard('{Escape}');
    expect(screen.queryByRole('textbox', { name: /Quick add in/ })).toBeNull();
    expect(plus).toHaveFocus();
  });

  it('loads more per group', async () => {
    seedTaskRows(125);
    const user = userEvent.setup();
    await openTasks('/tasks?view=list', client);
    const list = await screen.findByRole('region', { name: 'Task list' });
    expect(list.querySelectorAll('[data-task-key]')).toHaveLength(100);
    await user.click(within(list).getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(list.querySelectorAll('[data-task-key]')).toHaveLength(125);
    });
  }, 15_000);

  it.each([
    ['status', 'manual', true],
    ['status', 'priority', false],
    ['assignee', 'manual', false],
    ['priority', 'manual', false],
    ['type', 'manual', false],
    ['none', 'manual', false],
  ])('reorder availability for %s / %s is %s', async (group, order, enabled) => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks(`/tasks?view=list&group=${group}&order=${order}`, client);
    await openTaskMenu('T-1');
    await screen.findByRole('menu');
    expect(screen.queryByRole('menuitem', { name: 'Move down' }) !== null).toBe(enabled);
    if (enabled) {
      await user.click(await screen.findByRole('menuitem', { name: 'Move down' }));
      await waitFor(() => {
        expect(mockTasks.writes).toHaveLength(1);
      });
      expect(mockTasks.writes[0]?.body).toEqual({ status: 'todo', after: 'T-2' });
    }
  });
});
