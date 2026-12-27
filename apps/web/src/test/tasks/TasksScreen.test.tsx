import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { handlers, mockTasks, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';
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
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

// Integration tests render the lazy screens in jsdom; the shared machine can be slow.
describe('Tasks screen (B1)', { timeout: 15_000 }, () => {
  it('renders the header, tabs, counts, filters and built-in views', async () => {
    await openTasks('/tasks', client);
    expect(await screen.findByRole('heading', { name: 'Tasks', level: 1 })).toBeInTheDocument();
    expect(await screen.findByText(/\d+ open/)).toBeInTheDocument();
    const bar = screen.getByRole('heading', { name: 'Tasks', level: 1 }).parentElement;
    if (!bar) throw new Error('Missing view bar');
    const layout = within(bar).getByRole('navigation', { name: 'Task layout' });
    expect(within(layout).getByRole('button', { name: 'Board' })).toHaveAttribute(
      'aria-current',
      'page',
    );
    expect(within(layout).getByRole('button', { name: 'List' })).not.toHaveAttribute(
      'aria-current',
    );
    const actions = bar.querySelector<HTMLElement>('[data-view-bar="end"]');
    if (!actions) throw new Error('Missing view actions');
    expect(within(actions).getByText(/\d+ open/)).toHaveClass('text-fg-3', 'text-sm');
    expect(within(actions).getByRole('combobox', { name: 'View' })).toHaveTextContent('All tasks');
    expect(within(actions).getByRole('button', { name: 'Saved views' })).toBeInTheDocument();
    expect(within(actions).getByRole('button', { name: 'Display' })).toBeInTheDocument();
    expect(within(actions).getByRole('button', { name: 'New task' })).toBeInTheDocument();
    expect(screen.getByRole('group', { name: 'Task types' })).toHaveTextContent(/Development\s+\d/);
    expect(screen.getByRole('combobox', { name: 'Assignee' })).toBeInTheDocument();
    expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Display' })).toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'View' })).toHaveTextContent('All tasks');
    expect(screen.getByRole('button', { name: 'New task' })).toBeInTheDocument();
    expect(screen.getByRole('combobox', { name: 'Assignee' })).toHaveTextContent('Everyone');
    expect(screen.getByRole('textbox', { name: 'Filter tasks' })).toHaveAttribute(
      'placeholder',
      'Filter tasks',
    );
    const typeChips = screen.getByRole('group', { name: 'Task types' });
    expect(within(typeChips).getByRole('button', { name: /^All / })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    for (const [label, token] of [
      ['Development', 's1'],
      ['Marketing', 's2'],
      ['Sales', 's3'],
      ['A/B test', 's4'],
      ['Infrastructure', 's5'],
      ['Wrapt', 's6'],
    ] as const) {
      const chip = within(typeChips).getByRole('button', { name: new RegExp(`^${label}`) });
      expect(chip).toHaveClass('h-6', 'rounded-sm', 'border', 'text-sm', 'font-medium');
      expect(chip.querySelector('[aria-hidden="true"]')).toHaveStyle({
        backgroundColor: `var(--${token})`,
      });
      expect(chip.querySelector('[aria-live]')).toHaveClass('font-mono', 'text-2xs', 'opacity-70');
    }
  });

  it('strips URL defaults on navigation', async () => {
    const { router } = await openTasks('/tasks?view=list&owner=me&peek=T-1', client);
    await screen.findByRole('button', { name: 'Board', hidden: true });
    await act(() =>
      router.navigate({
        to: '/tasks',
        search: {
          view: 'board',
          q: '',
          group: 'status',
          order: 'priority',
          done: '14d',
          props: 'priority,type,labels,due,assignee',
          suggested: undefined,
        },
      }),
    );
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.searchStr).toBe('');
  });

  it('defaults to recent completed tasks and keeps All open explicitly selectable', async () => {
    const done = [...mockTasks.items.values()].find((task) => task.status === 'done');
    if (!done) throw new Error('Missing completed fixture');
    done.completed_at = new Date().toISOString();
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks', client);
    const column = await screen.findByRole('region', { name: 'Done' });
    expect(column).toHaveTextContent(done.key);
    expect(screen.queryByRole('region', { name: 'Canceled' })).toBeNull();
    await user.click(screen.getByRole('combobox', { name: 'View' }));
    await user.click(await screen.findByRole('option', { name: 'All open' }));
    await waitFor(() => {
      expect(router.state.location.search.builtin).toBe('all_open');
    });
    await waitFor(() =>
      expect(screen.getByRole('region', { name: 'Done' })).toHaveTextContent('Drop a task here'),
    );
    await user.click(screen.getByRole('combobox', { name: 'View' }));
    await user.click(await screen.findByRole('option', { name: 'All tasks' }));
    await waitFor(() => {
      expect(router.state.location.search.builtin).toBeUndefined();
    });
    await waitFor(() =>
      expect(screen.getByRole('region', { name: 'Done' })).toHaveTextContent(done.key),
    );
  });

  it('uses stored recolours and custom type colours in the filter dots', async () => {
    const development = mockTasks.types.find((type) => type.key === 'dev');
    if (!development) throw new Error('Missing type fixture');
    development.color = '#abc';
    mockTasks.types.push({
      ...development,
      key: 'research',
      label: 'Research',
      color: '#123456',
      position: 10,
    });
    await openTasks('/tasks', client);
    const developmentChip = await screen.findByRole('button', { name: /^Development / });
    const researchChip = await screen.findByRole('button', { name: /^Research / });
    expect(developmentChip.querySelector('[aria-hidden="true"]')).toHaveStyle({
      backgroundColor: '#abc',
    });
    expect(researchChip.querySelector('[aria-hidden="true"]')).toHaveStyle({
      backgroundColor: '#123456',
    });
    const all = screen.getByRole('button', { name: /^All / });
    expect(all.querySelector('[aria-hidden="true"]')).toBeNull();
    expect(screen.getByRole('button', { name: 'New task' })).toHaveAttribute(
      'data-variant',
      'primary',
    );
  });

  it('shows skeleton rows while loading', async () => {
    server.use(
      http.post('/api/v1/tasks\\:query', async () => {
        await delay(250);
        return HttpResponse.json({ groups: [] });
      }),
    );
    await openTasks('/tasks', client);
    expect(await screen.findByRole('status', { name: 'Loading tasks' })).toBeInTheDocument();
    expect(screen.queryByRole('progressbar')).toBeNull();
    await screen.findByText('No tasks match these filters', undefined, { timeout: 10_000 });
  }, 15_000);

  it('clears filters from the empty state', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?q=zzznomatch&type=dev&owner=none', client);
    await screen.findByText('No tasks match these filters');
    await user.click(screen.getByRole('button', { name: 'Clear filters' }));
    await waitFor(() => {
      expect(router.state.location.search.q).toBeUndefined();
    });
    expect(await screen.findByRole('region', { name: 'To do' })).toBeInTheDocument();
  });

  it('shows the server invalid_query detail and can retry', async () => {
    server.use(
      http.post('/api/v1/tasks\\:query', () =>
        HttpResponse.json(
          {
            code: 'invalid_query',
            detail: 'This condition is unavailable.',
            status: 400,
            title: 'Invalid query',
          },
          { status: 400 },
        ),
      ),
    );
    await openTasks('/tasks', client);
    expect(await screen.findByRole('alert')).toHaveTextContent('This condition is unavailable.');
    expect(
      within(screen.getByRole('alert')).getByRole('button', { name: 'Retry' }),
    ).toBeInTheDocument();
  });

  it('passes axe on the populated board', async () => {
    const { container } = await openTasks('/tasks', client);
    await screen.findByRole('region', { name: 'To do' });
    expect(mockTasks.items.size).toBeGreaterThan(0);
    expect(await runAxe(container)).toEqual([]);
  });
});
