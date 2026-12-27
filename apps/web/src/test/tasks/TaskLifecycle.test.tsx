import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { onlineManager } from '@tanstack/react-query';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { handlers, mockTasks, openTasks, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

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
async function ready(role: 'admin' | 'member' = 'admin') {
  const app = await openTasks('/tasks/T-1', client, false, role);
  await screen.findByRole('button', { name: 'Edit description' });
  return app;
}
async function menu(choice: string) {
  const user = userEvent.setup();
  await user.click(screen.getByRole('button', { name: 'Task actions' }));
  await user.click(await screen.findByRole('menuitem', { name: choice }));
}

describe('Visibility and subscription (C4, D14)', { timeout: 15_000 }, () => {
  it('restricts to current principals plus me, shows the lock and widens to Org', async () => {
    Object.assign(mockTasks.items.get('T-1') ?? {}, { principals: ['person-2'] });
    await ready();
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Set visibility: Org' }));
    expect(await screen.findByRole('button', { name: 'Set visibility: Restricted' })).toBeVisible();
    expect(screen.getByRole('img', { name: 'Restricted' })).toBeVisible();
    const viewer = mockTasks.items.get('T-1')?.created_by.user_id;
    expect(mockTasks.writes[0]?.body).toEqual({
      visibility: 'restricted',
      principals: ['person-2', viewer],
    });
    await user.click(screen.getByRole('button', { name: 'Set visibility: Restricted' }));
    expect(await screen.findByRole('button', { name: 'Set visibility: Org' })).toBeVisible();
    expect(mockTasks.writes[1]?.body).toEqual({ visibility: 'org', principals: [] });
  });

  it.each([403, 409])('shows the server detail for a %s visibility refusal', async (status) => {
    const detail =
      status === 403
        ? 'You need Share to widen this task.'
        : 'Clear the excerpt before widening access beyond its source.';
    server.use(
      http.post('/api/v1/tasks/T-1\\:setVisibility', () =>
        HttpResponse.json(
          { status, code: status === 403 ? 'forbidden' : 'conflict', title: 'Refused', detail },
          { status },
        ),
      ),
    );
    await ready();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Set visibility: Org' }));
    expect(await screen.findByText(detail)).toHaveAttribute('role', 'alert');
    expect(screen.getByRole('button', { name: 'Set visibility: Org' })).toBeVisible();
  });

  it('toggles subscription from the server subscribed field', async () => {
    await ready();
    const user = userEvent.setup();
    // Subscribe lives in the Activity header, which loads with the comments stream.
    expect(await screen.findByRole('button', { name: 'Unsubscribe' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await user.click(screen.getByRole('button', { name: 'Unsubscribe' }));
    expect(await screen.findByRole('button', { name: 'Subscribe' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    await user.click(screen.getByRole('button', { name: 'Subscribe' }));
    expect(await screen.findByRole('button', { name: 'Unsubscribe' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    expect(mockTasks.writes.map((w) => w.path)).toEqual([
      '/api/v1/tasks/T-1:unsubscribe',
      '/api/v1/tasks/T-1:subscribe',
    ]);
  });

  it('disables lifecycle and visibility writes while offline with the guard reason', async () => {
    await ready();
    act(() => {
      onlineManager.setOnline(false);
    });
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Set visibility: Org' })).toBeDisabled(),
    );
    expect(screen.getByRole('button', { name: 'Unsubscribe' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Task actions' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Task actions' })).toHaveAttribute(
      'title',
      'Offline',
    );
  });
});

describe('Archive, delete and restore (C4)', { timeout: 15_000 }, () => {
  it('archives and unarchives on the task page', async () => {
    await ready();
    await menu('Archive');
    expect(await screen.findByText('Archived')).toBeVisible();
    await menu('Unarchive');
    await waitFor(() => {
      expect(screen.queryByText('Archived')).toBeNull();
    });
    expect(mockTasks.items.get('T-1')?.archived_at).toBeNull();
  });

  it('requires confirmation before delete and restores within the deleted page state', async () => {
    await ready('member');
    await menu('Delete…');
    const confirm = within(await screen.findByRole('dialog', { name: 'Delete T-1?' }));
    expect(mockTasks.writes).toHaveLength(0);
    await userEvent.setup().click(confirm.getByRole('button', { name: 'Delete task' }));
    expect(await screen.findByRole('heading', { name: 'T-1 · deleted' })).toBeVisible();
    expect(mockTasks.items.get('T-1')?.deleted_at).not.toBeNull();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Restore task' }));
    expect(await screen.findByRole('button', { name: 'Edit description' })).toBeVisible();
    expect(mockTasks.items.get('T-1')?.deleted_at).toBeNull();
  });

  it('offers Delete to admins for another creator', async () => {
    Object.assign(mockTasks.items.get('T-1')?.created_by ?? {}, { user_id: 'person-2' });
    await ready();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Task actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Delete…' })).toBeVisible();
  });

  it('does not carry the deleted page state into another task', async () => {
    const { router } = await ready();
    await menu('Delete…');
    await userEvent.setup().click(
      within(await screen.findByRole('dialog', { name: 'Delete T-1?' })).getByRole('button', {
        name: 'Delete task',
      }),
    );
    await screen.findByRole('heading', { name: 'T-1 · deleted' });
    await act(() => router.navigate({ to: '/tasks/$key', params: { key: 'T-2' } }));
    expect(await screen.findByRole('region', { name: 'Task T-2' })).toBeVisible();
    expect(screen.queryByRole('button', { name: 'Restore task' })).toBeNull();
  });

  it('hides Delete for a member who is not the creator', async () => {
    Object.assign(mockTasks.items.get('T-1')?.created_by ?? {}, { user_id: 'person-2' });
    await ready('member');
    await userEvent.setup().click(screen.getByRole('button', { name: 'Task actions' }));
    expect(await screen.findByRole('menuitem', { name: 'Archive' })).toBeVisible();
    expect(screen.queryByRole('menuitem', { name: 'Delete…' })).toBeNull();
  });

  it('keeps the page usable after a refused deletion and shows its detail', async () => {
    server.use(
      http.delete('/api/v1/tasks/T-1', () =>
        HttpResponse.json(
          {
            status: 403,
            code: 'forbidden',
            title: 'Refused',
            detail: 'Only the creator or an admin may delete.',
          },
          { status: 403 },
        ),
      ),
    );
    await ready();
    await menu('Delete…');
    await userEvent.setup().click(
      within(await screen.findByRole('dialog', { name: 'Delete T-1?' })).getByRole('button', {
        name: 'Delete task',
      }),
    );
    expect(await screen.findByText('Only the creator or an admin may delete.')).toHaveAttribute(
      'role',
      'alert',
    );
    expect(await screen.findByRole('button', { name: 'Edit description' })).toBeVisible();
  });
});
