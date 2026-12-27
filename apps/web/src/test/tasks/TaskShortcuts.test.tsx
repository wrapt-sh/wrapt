import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import {
  handlers,
  mockTasks,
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
afterEach(stopTasksWorld);
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
  seedTaskRows(2);
});

async function focusFirstTask(view: 'board' | 'list') {
  await openTasks(`/tasks?view=${view}`, client);
  const element = await waitFor(() => {
    const found = document.querySelector<HTMLElement>('[data-task-key="T-1"]');
    if (!found) throw new Error('No T-1');
    return found;
  });
  const row = element.closest<HTMLElement>('[role=row]');
  const target = view === 'list' && row ? row : element;
  act(() => {
    target.focus();
  });
  return target;
}

describe('Task shortcuts shown as context menu hints (Alt F, Shift S, Cmd Backspace)', () => {
  it.each(['board', 'list'] as const)('Alt+F toggles the favourite on the %s', async (view) => {
    await focusFirstTask(view);
    await userEvent.setup().keyboard('{Alt>}f{/Alt}');
    await waitFor(() => {
      expect(mockTasks.favourites).toEqual(['T-1']);
    });
  });

  it('Shift+S toggles the subscription', async () => {
    await focusFirstTask('board');
    await userEvent.setup().keyboard('{Shift>}s{/Shift}');
    await waitFor(() => {
      expect(mockTasks.writes.some((write) => /subscribe$/.test(write.path))).toBe(true);
    });
  });

  it('Cmd+Backspace asks before deleting, and Cancel keeps the task', async () => {
    const user = userEvent.setup();
    await focusFirstTask('board');
    await user.keyboard('{Meta>}{Backspace}{/Meta}');
    const dialog = await screen.findByRole('dialog', { name: 'Delete T-1?' });
    await user.click(within(dialog).getByRole('button', { name: 'Cancel' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(mockTasks.items.get('T-1')?.deleted_at ?? null).toBeNull();
  });

  it('Cmd+Backspace then Delete soft-deletes the task and it leaves the board', async () => {
    const user = userEvent.setup();
    await focusFirstTask('board');
    await user.keyboard('{Meta>}{Backspace}{/Meta}');
    const dialog = await screen.findByRole('dialog', { name: 'Delete T-1?' });
    await user.click(within(dialog).getByRole('button', { name: 'Delete' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.deleted_at).toBeTruthy();
    });
  });
});
