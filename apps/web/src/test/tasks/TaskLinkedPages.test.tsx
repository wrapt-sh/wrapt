import { screen, waitFor, within } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { mockLinkItem, mockLinks } from '@/mocks/links';
import { handlers, openTasks, seedTaskRows, stopTasksWorld, tasksWorld } from '@/test/tasks-app';

/* A note that links `[[T-1]]` shows on the task as a linked item. */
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
  seedTaskRows(2);
});

const section = async () => {
  const panel = await screen.findByRole('region', { name: 'Task T-1' });
  return within(await within(panel).findByRole('region', { name: 'Linked' }));
};

describe('Linked pages on a task', { timeout: 15_000 }, () => {
  it('lists a note that mentions the task and one attached to it, not a thread', async () => {
    mockLinks.incoming.set('T-1', [
      mockLinkItem('N-2', 'mentions'),
      mockLinkItem('N-4', 'attached'),
      mockLinkItem('TH-1', 'works_on'),
    ]);
    await openTasks('/tasks/T-1', client, true);
    const linked = await section();
    expect(await linked.findByText('Note · N-2')).toBeVisible();
    const attached = linked.getByRole('link', { name: /Pricing page copy/ });
    expect(attached).toHaveAttribute('href', expect.stringContaining('N-4'));
    expect(linked.queryByText(/TH-1/)).toBeNull();
  });

  it('shows no group and no filler when nothing links here', async () => {
    mockLinks.incoming.set('T-1', []);
    await openTasks('/tasks/T-1', client, true);
    const panel = await screen.findByRole('region', { name: 'Task T-1' });
    await waitFor(() => {
      expect(mockLinks.requests.some((r) => r.subject === 'T-1')).toBe(true);
      expect(within(panel).queryByRole('status', { name: 'Loading links' })).toBeNull();
    });
    expect(within(panel).queryByText('Nothing else links here.')).toBeNull();
    await waitFor(() => {
      expect(within(panel).queryByRole('region', { name: 'Linked' })).toBeNull();
    });
  });
});
