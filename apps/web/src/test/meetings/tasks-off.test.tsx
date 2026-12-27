import { screen, within } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { freezeClock, open, server, setupMeetingsWorld } from './harness';

// The install state of Tasks (PL7): modules read it through the SDK hook; the shell frame reads
// its own copy, so the page still renders while the hook says Tasks is off. The rail's own Tasks
// link belongs to the shell, so the link checks are scoped to the Meetings regions.
const plugins = vi.hoisted(() => ({ tasks: false }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  usePluginEnabled: (plugin: string) => (plugin === 'tasks' ? plugins.tasks : true),
}));

setupMeetingsWorld();

const asked: string[] = [];
server.events.on('request:start', ({ request }) => {
  asked.push(new URL(request.url).pathname);
});
afterEach(() => {
  asked.length = 0;
  plugins.tasks = false;
});
const taskCalls = () => asked.filter((path) => path.startsWith('/api/v1/tasks'));

describe('Meetings with Tasks off (PL7)', () => {
  it('shows the action items without task chips or Create task, and reads no task', async () => {
    freezeClock();
    await open('/meetings/actions?owner=all');
    const view = within(
      await screen.findByRole('region', { name: 'Action items from recorded calls' }),
    );
    await view.findByRole('table');
    expect(
      view.queryAllByRole('link').filter((a) => a.getAttribute('href')?.startsWith('/tasks')),
    ).toEqual([]);
    expect(view.queryByRole('button', { name: 'Create task' })).toBeNull();
    expect(taskCalls()).toEqual([]);
  });

  it('shows the tasks of a meeting as plain text in the rail, with no link to Tasks', async () => {
    freezeClock();
    await open('/meetings/M-41');
    const aside = within(await screen.findByRole('complementary', { name: 'Meeting details' }));
    await aside.findByText('Team meeting');
    expect(
      aside.queryAllByRole('link').filter((a) => a.getAttribute('href')?.startsWith('/tasks')),
    ).toEqual([]);
    expect(taskCalls()).toEqual([]);
  });
});
