import { Avatar } from '@wrapt/ui';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { deferred } from '@/test/data-layer';
import { handlers, openTasks, seedTaskRows, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

const tom = MOCK_USERS[1]?.user;
const viewer = MOCK_USERS[0]?.user;
if (!tom || !viewer) throw new Error('Missing directory fixtures');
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
async function card(assigneeId: string | null) {
  seedTaskRows(1, { assignee_id: assigneeId });
  await openTasks('/tasks', client, true);
  return within(await screen.findByRole('group', { name: 'T-1 Task 1' }));
}

describe('TaskAssignee (ID2 adapter, D36)', { timeout: 15_000 }, () => {
  it('shows another person’s directory initials and accessible name with the shared avatar hue', async () => {
    const task = await card(tom.id);
    const reference = render(<Avatar name={tom.display_name} seed={tom.id} />);
    const avatar = await task.findByRole('img', { name: tom.display_name });
    await waitFor(() => {
      expect(avatar.querySelector('[data-avatar]')).toHaveAttribute('data-initials', 'TB');
    });
    const initials = avatar.querySelector<HTMLElement>('[data-avatar]');
    expect(avatar).toHaveAttribute('title', tom.display_name);
    expect(initials).toHaveClass('size-5', 'text-[8.5px]');
    expect(initials?.style.getPropertyValue('--av-h')).toBe(
      reference.container
        .querySelector<HTMLElement>('[data-avatar]')
        ?.style.getPropertyValue('--av-h'),
    );
    expect(avatar.querySelector('svg')).toBeNull();
    expect(avatar.innerHTML).not.toContain(tom.id);
    expect(task.queryByRole('img', { name: 'Assigned' })).toBeNull();
  });

  it('keeps the viewer’s name and initials without a directory request', async () => {
    const requests: string[] = [];
    server.events.on('request:start', ({ request }) => {
      if (new URL(request.url).pathname === '/api/v1/users:batchGet') requests.push(request.url);
    });
    const task = await card(viewer.id);
    const avatar = await task.findByRole('img', { name: viewer.display_name });
    await waitFor(() => {
      expect(avatar.querySelector('[data-avatar]')).toHaveAttribute('data-initials', 'ML');
    });
    expect(requests).toHaveLength(0);
  });

  it('uses Loading name until the directory answers', async () => {
    const response = deferred<Response>();
    server.use(http.get('/api/v1/users\\:batchGet', () => response.promise));
    const task = await card(tom.id);
    const avatar = await task.findByRole('img', { name: 'Loading name' });
    expect(avatar).toHaveAttribute('title', 'Loading name');
    expect(avatar.querySelector('[data-avatar]')).toBeNull();
    act(() => {
      response.resolve(HttpResponse.json({ items: [{ ...tom, active: true }] }));
    });
    expect(await task.findByRole('img', { name: tom.display_name })).toBeVisible();
  });

  it('uses Unknown person when the directory does not know the id', async () => {
    const task = await card('0192f3a0-0000-7000-8000-000000000099');
    const avatar = await task.findByRole('img', { name: 'Unknown person' });
    expect(avatar).toHaveAttribute('title', 'Unknown person');
    expect(avatar.innerHTML).not.toContain('0192f3a0-0000-7000-8000-000000000099');
  });

  it('uses Name unavailable after a failed directory request', async () => {
    server.use(
      http.get('/api/v1/users\\:batchGet', () =>
        HttpResponse.json({ code: 'internal' }, { status: 500 }),
      ),
    );
    const task = await card(tom.id);
    expect(await task.findByRole('img', { name: 'Name unavailable' })).toHaveAttribute(
      'title',
      'Name unavailable',
    );
  });
});
