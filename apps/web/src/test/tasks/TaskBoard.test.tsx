import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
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
import { updateTask } from '@/mocks/tasks';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(stopTasksWorld);
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

// Integration tests render the lazy screens in jsdom; the shared machine can be slow.
describe('Task board (B2)', { timeout: 15_000 }, () => {
  it('renders ordered status columns, counts, summary fields and empty drop targets', async () => {
    seedTaskRows(1, {
      blocked: true,
      children: { total: 5, done: 3 },
      due_date: '2000-01-01',
      labels: [{ id: 'label-1', name: 'web', color: 'accent' }],
    });
    await openTasks('/tasks', client);
    await screen.findByRole('region', { name: 'To do' });
    expect(
      screen
        .getAllByRole('region')
        .filter((el) => el.hasAttribute('data-slot'))
        .map((el) => el.getAttribute('aria-label')),
    ).toEqual(['Backlog', 'To do', 'In progress', 'In review', 'Done']);
    const column = screen.getByRole('region', { name: 'To do' });
    expect(within(column).getByRole('heading')).toHaveTextContent('To do 1');
    expect(column).toHaveTextContent('T-1');
    expect(column).toHaveTextContent('Task 1');
    expect(column).not.toHaveTextContent('Restricted');

    expect(column).toHaveTextContent('web');
    expect(within(column).getByText('Jan 1')).toHaveAttribute('title', 'Overdue');
    expect(within(column).getByRole('img', { name: 'Medium' })).toBeInTheDocument();
    expect(screen.getAllByText('Drop a task here')).toHaveLength(4);
    expect(within(column).getByRole('button', { name: 'New task in To do' })).toBeInTheDocument();
    expect(column).not.toHaveTextContent('Restricted');
  });

  it('moves with the Status submenu optimistically and priority order sends status only', async () => {
    seedTaskRows(2);
    const user = userEvent.setup();
    await openTasks('/tasks', client);
    mockTasks.delayMs = 1500;
    await openTaskMenu('T-1');
    expect(screen.queryByRole('menuitem', { name: 'Move up' })).toBeNull();
    await user.click(await screen.findByRole('menuitem', { name: /^Status/ }));
    fireEvent.click(await screen.findByRole('option', { name: 'In progress' }));
    await waitFor(() =>
      expect(
        within(screen.getByRole('region', { name: 'In progress' })).getByText('T-1'),
      ).toBeInTheDocument(),
    );
    expect(mockTasks.items.get('T-1')?.status).toBe('todo');
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    expect(mockTasks.writes[0]?.body).toMatchObject({ status: 'in_progress' });
  });

  it('manual menu reordering sends anchors and displays the overlay before the response', async () => {
    seedTaskRows(3);
    const user = userEvent.setup();
    await openTasks('/tasks?order=manual', client);
    mockTasks.delayMs = 1500;
    await openTaskMenu('T-2');
    await user.click(await screen.findByRole('menuitem', { name: 'Move up' }));
    await waitFor(() => {
      expect(
        within(screen.getByRole('list', { name: 'To do items' }))
          .getAllByRole('link')
          .map((el) => el.textContent),
      ).toEqual(['Task 2', 'Task 1', 'Task 3']);
    });
    expect(mockTasks.writes).toHaveLength(0);
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    expect(mockTasks.writes[0]?.body).toEqual({ status: 'todo', before: 'T-1' });
  });

  it('loads a coherent group chain, then preserves inserted and boundary-crossing tasks once on refresh', async () => {
    seedTaskRows(150);
    const user = userEvent.setup();
    await openTasks('/tasks?order=manual', client);
    const column = await screen.findByRole('region', { name: 'To do' });
    await user.click(within(column).getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(column.querySelectorAll('[data-task-key]')).toHaveLength(150);
    });
    const first = mockTasks.items.get('T-1');
    if (!first) throw new Error('No fixture');
    mockTasks.items.set('T-151', {
      ...first,
      id: 'new-task-id',
      key: 'T-151',
      ref: 'T-151',
      title: 'Inserted before boundary',
      rank: 'Zz',
    });
    updateTask('T-140', { priority: 'urgent' });
    const crossing = mockTasks.items.get('T-140');
    if (crossing) crossing.rank = 'Zy';
    await act(() => client.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'tasks' }));
    await waitFor(() => {
      expect(column.querySelectorAll('[data-task-key]')).toHaveLength(151);
    });
    expect(within(column).getAllByText('T-140')).toHaveLength(1);
    expect(within(column).getByText('Inserted before boundary')).toBeInTheDocument();
  }, 30_000);

  it('bounds a column at 200 and opens a status-filtered list', async () => {
    seedTaskRows(230);
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client);
    const column = await screen.findByRole('region', { name: 'To do' });
    await user.click(within(column).getByRole('button', { name: 'Load more' }));
    await waitFor(() => {
      expect(column.querySelectorAll('[data-task-key]')).toHaveLength(200);
    });
    expect(column).toHaveTextContent('Showing 200 of 230');
    expect(within(column).queryByRole('button', { name: 'Load more' })).toBeNull();
    await user.click(within(column).getByRole('button', { name: 'Open as list' }));
    await waitFor(() => {
      expect(router.state.location.search).toMatchObject({ view: 'list', q: 'status:todo' });
    });
  }, 30_000);
});
