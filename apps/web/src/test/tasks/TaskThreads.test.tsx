import { screen, within } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { resetMockThreads } from '@/mocks/threads';
import { handlers, openTasks, seedTaskRows, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

/*
 * Where Tasks puts what Threads contributes to a task (`taskExtras.Agents`). What the agent box does
 * is in `src/test/threads/task-agents.test.tsx`.
 */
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
  resetMockThreads();
});
const world = (features: readonly string[]) => {
  const client = tasksWorld(features);
  seedTaskRows(2);
  return client;
};

describe('Agent threads on a task', { timeout: 15_000 }, () => {
  it.each([
    ['page', '/tasks/T-1'],
    ['drawer', '/tasks?peek=T-1'],
  ])(
    'are in the work column of the %s, after the description and before the sub-tasks',
    async (_, url) => {
      await openTasks(url, world(['tasks.enabled', 'threads.enabled']), true);
      const panel = await screen.findByRole('region', { name: 'Task T-1' });
      const agents = await within(panel).findByRole('region', { name: 'Agent threads' });
      expect(await within(agents).findByRole('button', { name: 'Start thread' })).toBeVisible();
      const order = [...panel.querySelectorAll('#description, #threads, #sub-tasks')].map(
        (element) => element.id,
      );
      expect(order).toEqual(['description', 'threads', 'sub-tasks']);
      expect(panel.querySelector('#threads')).toContainElement(agents);
      expect(panel.querySelector('[data-slot="task-rail"]')).not.toContainElement(agents);
    },
  );

  it('are not there when Threads is off', async () => {
    await openTasks('/tasks/T-1', world(['tasks.enabled']), true);
    const panel = await screen.findByRole('region', { name: 'Task T-1' });
    await within(panel).findByRole('button', { name: 'Edit description' });
    expect(within(panel).queryByRole('region', { name: 'Agent threads' })).toBeNull();
    expect(panel.querySelector('#threads')).toBeEmptyDOMElement();
  });
});
