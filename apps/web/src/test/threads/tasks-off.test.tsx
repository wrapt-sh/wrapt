import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { mockThreads } from '@/mocks/threads';
import { open, server, setupThreadsWorld } from './harness';

// The install state of Tasks (PL7): modules read it through the SDK hook.
const plugins = vi.hoisted(() => ({ tasks: false }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'tasks' ? plugins.tasks : true),
}));

setupThreadsWorld();

const asked: string[] = [];
server.events.on('request:start', ({ request }) => {
  asked.push(new URL(request.url).pathname);
});
afterEach(() => {
  asked.length = 0;
  plugins.tasks = false;
});

const composer = () => screen.findByRole('textbox', { name: 'Message for a new thread' });

describe('the new-thread composer with Tasks off (PL7)', () => {
  it('has no task tag and reads no task, even with a task in the URL', async () => {
    await open('/threads?task=T-1');
    expect(await composer()).toHaveAttribute(
      'placeholder',
      expect.stringMatching(/^Ask anything\./),
    );
    expect(screen.queryByText('T-1')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Remove task' })).toBeNull();
    // A task alone does not make the thread startable.
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
    await waitFor(() => {
      expect(asked.filter((path) => path.startsWith('/api/v1/tasks'))).toEqual([]);
    });
  });

  it('sends no task while Tasks is off', async () => {
    const user = userEvent.setup();
    await open('/threads?task=T-1');
    await user.type(await composer(), 'Check the links{Enter}');
    await waitFor(() => {
      expect(mockThreads.writes.some((w) => w.path === '/api/v1/threads')).toBe(true);
    });
    const body = mockThreads.writes.find((w) => w.path === '/api/v1/threads')?.body;
    expect(body).toMatchObject({ message: 'Check the links' });
    expect(body).not.toHaveProperty('task');
  });

  it('shows the task tag while Tasks is enabled', async () => {
    plugins.tasks = true;
    await open('/threads?task=T-1');
    expect(await screen.findByRole('button', { name: 'Remove task' })).toBeVisible();
    expect(screen.getByText('T-1')).toBeVisible();
  });
});
