import { screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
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
  const other = mockTasks.items.get('T-2');
  if (other) other.assignee_id = '0192f3a0-0000-7000-8000-000000000002';
});

describe('Assignee adapter', () => {
  it('opens the shared picker from the task page property and clears the assignee', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks/T-1', client);
    await user.click(await screen.findByRole('button', { name: 'Set assignee: Maya Lind' }));
    await user.click(await screen.findByRole('option', { name: /^No assignee/ }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.assignee_id).toBeNull();
    });
  });

  it('opens the adapter with A and offers assignees seen on loaded tasks', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks', client, true);
    await screen.findByRole('link', { name: 'Task 1' });
    await user.keyboard('a');
    const adapter = within(await screen.findByRole('group', { name: 'Assignee' }));
    await user.click(await adapter.findByRole('button', { name: 'Tom Becker' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.assignee_id).toBe('0192f3a0-0000-7000-8000-000000000002');
    });
  });

  it('carries the assignee of an owner view into New task without showing a field for it', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?owner=me&new=1', client, true);
    const title = await screen.findByRole('textbox', { name: 'Title' });
    expect(screen.queryByRole('group', { name: 'Assignee' })).toBeNull();
    await user.type(title, 'A fictional follow-up');
    await user.click(screen.getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(mockTasks.writes.at(-1)?.body).toMatchObject({
        title: 'A fictional follow-up',
        assignee_id: MOCK_USERS[0]?.user.id,
      });
    });
  });
});
