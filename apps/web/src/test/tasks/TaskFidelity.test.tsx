import { act, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { handlers, openTasks, seedTaskRows, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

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
  seedTaskRows(3);
});

describe('Task list fidelity (T-F8)', { timeout: 15_000 }, () => {
  it('gives the scroll container the remaining height and a 14px filter gap', async () => {
    await openTasks('/tasks?view=list', client);
    const list = await screen.findByRole('region', { name: 'Task list' });
    const grid = screen.getByRole('grid', { name: 'Tasks' });
    expect(list).toHaveClass('mt-3.5', 'flex', 'min-h-0', 'flex-col');
    expect(grid).toHaveClass('min-h-0', 'flex-1', 'overflow-auto');
    expect(grid.className).not.toMatch(/max-h-|mt-/);
  });

  it('tints the keyboard cursor only while focus is inside the list', async () => {
    await openTasks('/tasks?view=list', client);
    const grid = await screen.findByRole('grid', { name: 'Tasks' });
    const highlighted = () => grid.querySelectorAll('[data-task-key][data-highlighted="true"]');
    const cursor = () => grid.querySelector('[data-task-key][data-active="true"]');
    expect(highlighted()).toHaveLength(0);
    expect(cursor()).toHaveAttribute('data-task-key', 'T-1');
    expect(grid.querySelector('[aria-selected="true"]')).toBeNull();
    const first = document.getElementById('task-list-todo:T-1');
    expect(first).toHaveAttribute('tabindex', '0');
    act(() => {
      grid.focus();
    });
    expect(highlighted()).toHaveLength(1);
    expect(highlighted()[0]).toHaveAttribute('data-task-key', 'T-1');
    const user = userEvent.setup();
    await user.keyboard('j');
    expect(highlighted()[0]).toHaveAttribute('data-task-key', 'T-2');
    await user.keyboard('k{ArrowDown}{ArrowUp}');
    expect(highlighted()[0]).toHaveAttribute('data-task-key', 'T-1');
    expect(first).toHaveFocus();
    act(() => {
      screen.getByRole('button', { name: 'New task' }).focus();
    });
    await waitFor(() => {
      expect(highlighted()).toHaveLength(0);
    });
    expect(cursor()).toHaveAttribute('data-task-key', 'T-1');
    expect(grid.querySelector('[aria-selected="true"]')).toBeNull();
    expect(first).toHaveAttribute('tabindex', '0');
    act(() => {
      first?.focus();
    });
    expect(highlighted()[0]).toHaveAttribute('data-task-key', 'T-1');
  });
});
