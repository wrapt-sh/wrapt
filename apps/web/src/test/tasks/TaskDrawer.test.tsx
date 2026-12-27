import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockState } from '@/mocks/state';
import { mockBootstrap } from '@/shell/mocks/user';
import { runAxe } from '@/test/axe';
import {
  handlers,
  mockTasks,
  openTasks,
  seedTaskRows,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';

const server = setupServer(...handlers);
const defaultZone = mockBootstrap.preferences.time_zone ?? null;
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
  vi.useRealTimers();
  mockBootstrap.preferences.time_zone = defaultZone;
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
  seedTaskRows(2, { assignee_id: null, due_date: '2020-10-23' });
});

describe('Task drawer (UI4 D37)', { timeout: 15_000 }, () => {
  it.each(['board', 'list'] as const)('%s Mod+Enter opens the full page', async (view) => {
    const user = userEvent.setup();
    const { router } = await openTasks(`/tasks?view=${view}`, client, true);
    await screen.findByRole('link', { name: 'Task 1' });
    document.getElementById(`task-${view}-todo:T-1`)?.focus();
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-1');
    });
    expect(router.state.location.search.peek).toBeUndefined();
  });

  it('shows a dash for no due date and no overdue warning for completed tasks', async () => {
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing task');
    task.due_date = null;
    const { router } = await openTasks('/tasks?peek=T-1', client, true);
    const drawer = await screen.findByRole('dialog', { name: 'Task 1' });
    expect(
      await within(drawer).findByRole('button', { name: 'Set due: Add due date' }),
    ).toHaveTextContent('Add due date');
    Object.assign(task, { status: 'done', due_date: '2020-10-23', version: task.version + 1 });
    await act(() =>
      client.invalidateQueries({ predicate: (query) => query.queryKey[0] === 'tasks' }),
    );
    const due = await within(drawer).findByRole('button', { name: 'Set due: Oct 23' });
    expect(due).not.toHaveClass('text-bad-ink');
    expect(router.state.location.search.peek).toBe('T-1');
  });

  it.each([
    ['drawer', 'Pacific/Kiritimati', 'Oct 25', true],
    ['page', 'Pacific/Kiritimati', 'Oct 25', true],
    ['drawer', 'Pacific/Pago_Pago', 'Oct 23', false],
    ['page', 'Pacific/Pago_Pago', 'Oct 23', false],
  ] as const)('uses the viewer’s %s dates in %s', async (surface, zone, created, overdue) => {
    vi.useFakeTimers({ toFake: ['Date'] });
    vi.setSystemTime(new Date('2026-10-24T10:30:00Z'));
    mockState.preferences.time_zone = zone;
    mockBootstrap.preferences.time_zone = zone;
    const task = mockTasks.items.get('T-1');
    if (!task) throw new Error('Missing task');
    task.due_date = '2026-10-24';
    task.created_at = '2026-10-24T10:30:00Z';
    await openTasks(surface === 'drawer' ? '/tasks?peek=T-1' : '/tasks/T-1', client, true);
    const panel = await screen.findByRole('region', { name: 'Task T-1' });
    await within(panel).findByRole('button', { name: 'Edit description' });
    const due = within(panel).getByRole('button', {
      name: `Set due: Oct 24${overdue ? ', overdue' : ''}`,
    });
    expect(due.classList.contains('text-bad-ink')).toBe(overdue);
    const time = within(panel)
      .getByText(/^Created /)
      .querySelector('time');
    expect(time).toHaveTextContent(created);
    expect(time).toHaveAttribute('datetime', task.created_at);
  });

  it.each([
    ['board', 'click'],
    ['board', 'Enter'],
    ['list', 'click'],
    ['list', 'Enter'],
  ] as const)(
    '%s %s peeks over the board, keeps search, and Back restores focus',
    async (view, gesture) => {
      const user = userEvent.setup();
      const { router } = await openTasks(`/tasks?view=${view}&type=dev&order=manual`, client, true);
      const link = await screen.findByRole('link', { name: 'Task 1' });
      const boardSearch = { ...router.state.location.search };
      const surface = document.getElementById(`task-${view}-todo:T-1`);
      if (!surface) throw new Error('Missing task surface');
      if (gesture === 'click') await user.click(link);
      else {
        surface.focus();
        await user.keyboard('{Enter}');
      }
      const drawer = await screen.findByRole('dialog', { name: 'Task 1' });
      const title = await within(drawer).findByRole('heading', { name: 'Task 1' });
      await waitFor(() => expect(title).toHaveFocus());
      expect(router.state.location.pathname).toBe('/tasks');
      expect(router.state.location.search).toMatchObject({
        ...boardSearch,
        type: 'dev',
        order: 'manual',
        peek: 'T-1',
      });
      expect(surface).toBeInTheDocument();
      act(() => {
        router.history.back();
      });
      await waitFor(() => {
        expect(screen.queryByRole('dialog')).toBeNull();
      });
      expect(router.state.location.search).toMatchObject(boardSearch);
      expect(router.state.location.search.peek).toBeUndefined();
      await waitFor(() => expect(surface).toHaveFocus());
    },
  );

  it.each(['board', 'list'] as const)(
    '%s preserves native full-page links for modified and middle clicks',
    async (view) => {
      const { router } = await openTasks(`/tasks?view=${view}`, client, true);
      const link = await screen.findByRole('link', { name: 'Task 1' });
      expect(link).toHaveAttribute('href', '/tasks/T-1');
      // Observe cancellation after the React handler, then suppress jsdom's unimplemented navigation.
      const prevented: boolean[] = [];
      const observe = (event: MouseEvent) => {
        prevented.push(event.defaultPrevented);
        event.preventDefault();
      };
      document.addEventListener('click', observe);
      document.addEventListener('auxclick', observe);
      try {
        fireEvent.click(link, { metaKey: true });
        fireEvent.click(link, { ctrlKey: true });
        fireEvent(link, new MouseEvent('auxclick', { button: 1, bubbles: true, cancelable: true }));
        expect(prevented).toEqual([false, false, false]);
        expect(router.state.location.search.peek).toBeUndefined();
      } finally {
        document.removeEventListener('click', observe);
        document.removeEventListener('auxclick', observe);
      }
    },
  );

  it('has one header row, one editable dialog title, the rail and the sections in order, and a full-page action', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?peek=T-1', client, true);
    const drawer = await screen.findByRole('dialog', { name: 'Task 1' });
    const panel = await within(drawer).findByRole('region', { name: 'Task T-1' });
    await within(panel).findByRole('button', { name: 'Edit description' });
    const header = drawer.querySelector('[data-slot="drawer-header"]');
    expect(header).not.toBeNull();
    const chrome = within(header as HTMLElement);
    expect(chrome.getByText('T-1')).toBeVisible();
    expect(
      chrome.getByText('Development').parentElement?.querySelector('[aria-hidden]'),
    ).toHaveStyle({
      backgroundColor: 'var(--s1)',
    });
    expect(chrome.getByRole('link', { name: 'Open full page' })).toHaveAttribute(
      'href',
      '/tasks/T-1',
    );
    expect(chrome.getByRole('button', { name: 'Copy link' })).toBeVisible();
    expect(chrome.getByRole('button', { name: 'Task actions' })).toBeVisible();
    expect(chrome.getByRole('button', { name: 'Close' })).toBeVisible();
    expect(chrome.queryByRole('heading')).toBeNull();
    expect(within(drawer).getAllByRole('heading', { name: 'Task 1' })).toHaveLength(1);
    expect(within(drawer).getAllByRole('link', { name: 'Open full page' })).toHaveLength(1);
    expect(within(drawer).queryByRole('button', { name: 'Rename task' })).toBeNull();
    expect([...panel.querySelectorAll('dl dt')].map((el) => el.textContent)).toEqual([
      'Status',
      'Priority',
      'Assignee',
      'Type',
      'Tags',
      'Due date',
      'Parent',
      'Visibility',
    ]);
    expect(
      within(panel).getByRole('button', { name: 'Set assignee: No assignee' }),
    ).toHaveTextContent('No assignee');
    expect(within(panel).getByRole('button', { name: 'Set due: Oct 23, overdue' })).toHaveClass(
      'text-bad-ink',
    );
    // The rail comes after the title and before the work, so that the keyboard meets it there too.
    expect([...panel.querySelectorAll('section[id]')].map((el) => el.id)).toEqual([
      'details',
      'resources',
      'relations',
      'pull-requests',
      'suggestion',
      'description',
      'sub-tasks',
      'activity',
    ]);
    const rail = panel.querySelector<HTMLElement>('[data-slot="task-rail"]');
    if (!rail) throw new Error('Missing rail');
    expect(
      within(rail)
        .getAllByRole('heading')
        .map((el) => el.textContent),
    ).toEqual(['Properties', 'Development', 'Links']);
    expect(within(rail).getByRole('button', { name: 'Add link' })).toBeVisible();
    expect(within(rail).getByText(/^Created /)).toBeVisible();
    expect(within(panel).queryByText('No attachments yet.')).toBeNull();
    expect(within(panel).getByLabelText('Attach files')).toHaveAttribute('type', 'file');
    expect(await runAxe(drawer)).toEqual([]);
    const title = within(drawer).getByRole('heading', { name: 'Task 1' });
    title.focus();
    await user.keyboard('{Enter}');
    const input = within(drawer).getByRole('textbox', { name: 'Title' });
    expect(input).toHaveFocus();
    expect(drawer).toHaveAccessibleName('Task 1');
    await user.clear(input);
    await user.type(input, 'Renamed task{Enter}');
    await waitFor(() => expect(drawer).toHaveAccessibleName('Renamed task'));
    await user.click(chrome.getByRole('link', { name: 'Open full page' }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-1');
    });
    expect(router.state.location.search.peek).toBeUndefined();
  });

  it('updates the board live when status, priority and assignee change in the drawer', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?peek=T-1', client, true);
    const drawer = await screen.findByRole('dialog', { name: 'Task 1' });
    await within(drawer).findByRole('button', { name: 'Edit description' });
    for (const [property, choice] of [
      ['Status', 'In progress'],
      ['Priority', 'High'],
      ['Assignee', 'Me'],
    ] as const) {
      await user.click(
        within(drawer).getByRole('button', {
          name: new RegExp(`^Set ${property.toLowerCase()}:`),
        }),
      );
      const picker = await screen.findByRole('listbox');
      await user.click(
        await screen.findByRole('option', { name: new RegExp(`^${choice}(\\s|$)`) }),
      );
      await waitFor(() => expect(picker).not.toBeInTheDocument());
    }
    await waitFor(() => {
      const card = document.getElementById('task-board-in_progress:T-1');
      expect(card?.closest('section[aria-label]')).toHaveAttribute('aria-label', 'In progress');
      expect(
        within(card as HTMLElement).getByRole('img', { name: 'High', hidden: true }),
      ).toBeInTheDocument();
      expect(
        within(card as HTMLElement).getByRole('img', { name: 'Maya Lind', hidden: true }),
      ).toBeInTheDocument();
    });
    expect(mockTasks.items.get('T-1')).toMatchObject({ status: 'in_progress', priority: 'high' });
  });

  it('keeps subscribe in Activity and lifecycle actions in the menu and names the deleted and restored dialog', async () => {
    const user = userEvent.setup();
    mockTasks.subscriptions.delete('T-1');
    await openTasks('/tasks?peek=T-1', client, true);
    const drawer = await screen.findByRole('dialog', { name: 'Task 1' });
    await within(drawer).findByRole('button', { name: 'Edit description' });
    await waitFor(() => {
      expect(within(drawer).getByRole('heading', { name: 'Task 1' })).toHaveFocus();
    });
    // Subscribe sits in the Activity header, not in the menu.
    await user.click(await within(drawer).findByRole('button', { name: 'Subscribe' }));
    await waitFor(() => {
      expect(mockTasks.subscriptions.get('T-1')?.size).toBe(1);
    });
    await user.click(within(drawer).getByRole('button', { name: 'Task actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Archive' })).toBeVisible();
    await user.click(screen.getByRole('menuitem', { name: 'Delete…' }));
    const confirmation = await screen.findByRole('dialog', { name: 'Delete T-1?' });
    await user.click(within(confirmation).getByRole('button', { name: 'Delete task' }));
    await waitFor(() => {
      expect(drawer).toHaveAccessibleName('T-1 · deleted');
    });
    await user.click(within(drawer).getByRole('button', { name: 'Restore task' }));
    await waitFor(() => {
      expect(drawer).toHaveAccessibleName('Task 1');
    });
  });
});
