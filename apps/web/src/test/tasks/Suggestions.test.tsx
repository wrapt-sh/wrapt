import { act, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { delay, http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { runAxe } from '@/test/axe';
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
afterEach(async () => {
  // A recorded mock write can precede the client's command completion and refetches.
  // Let the command settle before replacing its server and data layer for the next test.
  await waitFor(() => {
    expect(client.isMutating()).toBe(0);
  });
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});
async function ready() {
  await openTasks('/tasks/T-8', client, true);
  await screen.findByRole('button', { name: 'Edit description' });
  return within(screen.getByRole('region', { name: 'Suggestion' }));
}

describe('Suggestion panel (C5, D15)', { timeout: 15_000 }, () => {
  it('shows provenance, excerpt, AI, age, assignee hint and duplicate chips', async () => {
    Object.assign(mockTasks.items.get('T-8') ?? {}, {
      created_at: new Date(Date.now() - 2 * 86_400_000).toISOString(),
    });
    const panel = await ready();
    expect(panel.getByText('Suggested')).toBeVisible();
    expect(panel.getByText('AI')).toBeVisible();
    expect(panel.getByText('A fictional action item from the demo.')).toBeVisible();
    expect(panel.getByText('2 days ago')).toBeVisible();
    expect(panel.getByText('Suggested assignee')).toBeVisible();
    expect(await panel.findByText('Tom Becker')).toBeVisible();
    expect(panel.getAllByRole('link', { name: /T-1/ })).toHaveLength(2);
    expect(await runAxe(screen.getByRole('region', { name: 'Task T-8' }))).toEqual([]);
  });

  it.each([
    ['Accept', 'todo', 'To do'],
    ['Accept to Backlog', 'backlog', 'Backlog'],
  ] as const)(
    '%s sends accept and displays its optimistic status',
    async (choice, status, label) => {
      const panel = await ready();
      mockTasks.delayMs = 600;
      await userEvent.setup().click(panel.getByRole('button', { name: choice }));
      expect(screen.getByRole('button', { name: `Set status: ${label}` })).toBeVisible();
      expect(mockTasks.items.get('T-8')?.status).toBe('suggested');
      await waitFor(() => {
        expect(mockTasks.items.get('T-8')?.status).toBe(status);
      });
      expect(mockTasks.writes[0]?.path).toBe('/api/v1/tasks/T-8:accept');
      expect(mockTasks.writes[0]?.body).toEqual({ status });
    },
  );

  it('rolls a refused acceptance back to Suggested', async () => {
    const panel = await ready();
    mockTasks.delayMs = 300;
    mockTasks.failWrites = { status: 422, times: 1 };
    await userEvent.setup().click(panel.getByRole('button', { name: 'Accept' }));
    expect(screen.getByRole('button', { name: 'Set status: To do' })).toBeVisible();
    expect(await screen.findByRole('button', { name: 'Set status: Suggested' })).toBeVisible();
  });

  it('merges with duplicate and merged_into through the shared task picker', async () => {
    const panel = await ready();
    const user = userEvent.setup();
    await user.click(panel.getByRole('button', { name: 'Merge into…' }));
    const dialog = within(await screen.findByRole('dialog', { name: 'Merge T-8 into…' }));
    await user.type(dialog.getByRole('textbox', { name: 'Find task' }), 'Prepare');
    await user.click(await dialog.findByRole('button', { name: 'T-1 Prepare the product demo' }));
    await user.click(dialog.getByRole('button', { name: 'Merge suggestion' }));
    expect(await panel.findByRole('button', { name: 'Restore' })).toBeVisible();
    expect(mockTasks.writes[0]?.body).toEqual({ reason: 'duplicate', merged_into: 'T-1' });
    expect(mockTasks.items.get('T-8')?.status).toBe('canceled');
  });

  it('dismisses with dismissed and restores a suggestion within 30 days', async () => {
    const panel = await ready();
    await userEvent.setup().click(panel.getByRole('button', { name: 'Dismiss' }));
    expect(await panel.findByRole('button', { name: 'Restore' })).toBeVisible();
    expect(mockTasks.writes[0]?.body).toEqual({ reason: 'dismissed' });
    expect(mockTasks.items.get('T-8')?.archived_at).not.toBeNull();
    await userEvent.setup().click(panel.getByRole('button', { name: 'Restore' }));
    expect(await panel.findByRole('button', { name: 'Accept' })).toBeVisible();
    expect(mockTasks.items.get('T-8')?.status).toBe('suggested');
  });

  it('does not offer Restore after the 30 day dismissal window', async () => {
    Object.assign(mockTasks.items.get('T-8') ?? {}, {
      status: 'canceled',
      cancel_reason: 'dismissed',
      canceled_at: new Date(Date.now() - 31 * 86_400_000).toISOString(),
      archived_at: new Date().toISOString(),
    });
    const panel = await ready();
    expect(panel.queryByRole('button', { name: 'Restore' })).toBeNull();
    expect(panel.getByText('The 30 day restore window has expired.')).toBeVisible();
  });

  it('keeps normal status transitions unavailable until the suggestion is triaged', async () => {
    await ready();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Set status: Suggested' }));
    expect(
      await screen.findByText('Accept or dismiss this task from its suggestion panel.'),
    ).toBeVisible();
    expect(screen.queryByRole('option', { name: /^Canceled/ })).toBeNull();
  });

  it.each([
    ["Won't do", 'wont_do'],
    ['Duplicate', 'duplicate'],
    ['Obsolete', 'obsolete'],
  ])('an accepted suggestion offers the ordinary cancellation reason %s', async (label, reason) => {
    const panel = await ready();
    const user = userEvent.setup();
    await user.click(panel.getByRole('button', { name: 'Accept' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-8')?.status).toBe('todo');
    });
    await user.click(screen.getByRole('button', { name: 'Set status: To do' }));
    await user.click(await screen.findByRole('option', { name: /^Canceled/ }));
    expect(screen.queryByRole('option', { name: 'Dismissed' })).toBeNull();
    await user.click(await screen.findByRole('option', { name: label }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-8')?.cancel_reason).toBe(reason);
    });
  });
});

describe('Suggested view enrichment (C5, D15)', { timeout: 15_000 }, () => {
  it('shows flat pages of 25 real summaries, skeletons until enriched, and reads only the visible page', async () => {
    const suggestion = structuredClone(mockTasks.items.get('T-8')?.suggestion ?? null);
    seedTaskRows(30, {
      status: 'suggested',
      status_category: 'triage',
      suggestion,
      ai_provenance: { model: 'fictional' },
      source: { ref: 'M-41', anchor: null, excerpt: 'A fictional action.', meta: null },
    });
    const reads: string[] = [];
    server.use(
      http.get(/\/api\/v1\/tasks\/T-\d+$/, async ({ request }) => {
        const key = new URL(request.url).pathname.split('/').at(-1) ?? '';
        reads.push(key);
        await delay(350);
        return HttpResponse.json(mockTasks.items.get(key));
      }),
    );
    await openTasks('/tasks?builtin=suggested', client);
    const grid = await screen.findByRole('grid', { name: 'Suggested tasks' });
    expect(within(grid).getAllByRole('row')).toHaveLength(25);
    expect(within(grid).getAllByRole('status', { name: /Loading suggestion for T-/ })).toHaveLength(
      25,
    );
    await waitFor(() => {
      expect(within(grid).getAllByText('AI')).toHaveLength(25);
    });
    expect(reads).toHaveLength(25);
    expect(new Set(reads).size).toBe(25);
    expect(screen.getByRole('button', { name: 'Board' })).toBeDisabled();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Next page' }));
    await waitFor(() => {
      expect(
        screen.getByRole('grid', { name: 'Suggested tasks' }).querySelectorAll('[data-task-key]'),
      ).toHaveLength(5);
    });
    await waitFor(() => {
      expect(reads).toHaveLength(30);
    });
    expect(new Set(reads).size).toBe(30);
    await userEvent.setup().click(screen.getByRole('button', { name: 'Previous page' }));
    await waitFor(() => {
      expect(
        screen.getByRole('grid', { name: 'Suggested tasks' }).querySelectorAll('[data-task-key]'),
      ).toHaveLength(25);
    });
    expect(reads).toHaveLength(30);
  });

  it('opens Edit for the active suggested row', async () => {
    const { router } = await openTasks('/tasks?builtin=suggested', client);
    await screen.findByRole('grid', { name: 'Suggested tasks' });
    await screen.findAllByText('AI');
    act(() => {
      screen.getByRole('grid', { name: 'Suggested tasks' }).focus();
    });
    await userEvent.setup().keyboard('e');
    await waitFor(() => {
      expect(router.state.location.pathname).toMatch(/^\/tasks\/T-/);
    });
  });
});
