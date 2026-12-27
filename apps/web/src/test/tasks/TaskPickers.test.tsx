import { screen, waitFor, within } from '@testing-library/react';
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
  seedTaskRows(3);
});

const parentQuery = (key: string) =>
  client
    .getQueryCache()
    .getAll()
    .find(
      (query) =>
        query.queryKey[0] === 'tasks' &&
        query.queryKey[1] === 'entity' &&
        query.queryKey[2] === key,
    );

describe('Parent picker invalidation (B5, B6, D2)', { timeout: 15_000 }, () => {
  it('invalidates both cached parents when the active task is reparented', async () => {
    const task = mockTasks.items.get('T-1');
    if (task) task.parent = 'T-2';
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks/T-2', client);
    await screen.findByRole('heading', { name: 'Task 2' });
    await router.navigate({ to: '/tasks/$key', params: { key: 'T-3' } });
    await screen.findByRole('heading', { name: 'Task 3' });
    await router.navigate({ to: '/tasks', search: { q: '"Task 1"' } });
    await screen.findByRole('link', { name: 'Task 1' });
    expect(parentQuery('T-2')?.state.isInvalidated).toBe(false);
    expect(parentQuery('T-3')?.state.isInvalidated).toBe(false);
    await user.keyboard('{Shift>}p{/Shift}');
    const picker = within(await screen.findByRole('dialog', { name: 'Parent for T-1' }));
    await user.type(picker.getByRole('textbox', { name: 'Find parent task' }), 'Task 3');
    await user.click(await picker.findByRole('button', { name: 'T-3 Task 3' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.parent).toBe('T-3');
    });
    await waitFor(() => {
      expect(parentQuery('T-2')?.state.isInvalidated).toBe(true);
      expect(parentQuery('T-3')?.state.isInvalidated).toBe(true);
    });
  });
});
