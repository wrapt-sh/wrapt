import { act, screen, waitFor, within } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from '@/mocks/fixtures';
import { runAxe } from '@/test/axe';
import { deferred } from '@/test/data-layer';
import type { Task } from '@wrapt/api-client/platform';
import { handlers, openTasks, seedTaskRows, stopTasksWorld, tasksWorld } from '@/test/tasks-app';
import userEvent from '@testing-library/user-event';

const tom = MOCK_USERS[1]?.user;
if (!tom) throw new Error('Missing directory fixture');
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
async function properties(
  assigneeId: string | null,
  surface = 'page',
  labels: Task['labels'] = [],
) {
  seedTaskRows(1, { assignee_id: assigneeId, labels });
  await openTasks(surface === 'drawer' ? '/tasks?peek=T-1' : '/tasks/T-1', client, true);
}

describe('Task properties assignee directory', { timeout: 15_000 }, () => {
  it.each(['drawer', 'page'])(
    'uses the other person’s display name in the %s value and picker trigger',
    async (surface) => {
      await properties(tom.id, surface);
      expect(
        await screen.findByRole('button', { name: `Set assignee: ${tom.display_name}` }),
      ).toHaveTextContent(tom.display_name);
      expect(screen.queryByRole('button', { name: 'Set assignee: Assigned' })).toBeNull();
    },
  );

  it('keeps No assignee when unassigned', async () => {
    await properties(null);
    expect(
      await screen.findByRole('button', { name: 'Set assignee: No assignee' }),
    ).toHaveTextContent('No assignee');
  });

  it('uses Loading name until the directory answers', async () => {
    const response = deferred<Response>();
    server.use(http.get('/api/v1/users\\:batchGet', () => response.promise));
    await properties(tom.id);
    expect(
      await screen.findByRole('button', { name: 'Set assignee: Loading name' }),
    ).toHaveTextContent('Loading name');
    act(() => {
      response.resolve(HttpResponse.json({ items: [{ ...tom, active: true }] }));
    });
    expect(
      await screen.findByRole('button', { name: `Set assignee: ${tom.display_name}` }),
    ).toHaveTextContent(tom.display_name);
  });

  it('uses Unknown person for an id missing from the directory', async () => {
    await properties('0192f3a0-0000-7000-8000-000000000099');
    expect(
      await screen.findByRole('button', { name: 'Set assignee: Unknown person' }),
    ).toHaveTextContent('Unknown person');
  });

  it('uses Name unavailable when the directory request fails', async () => {
    server.use(
      http.get('/api/v1/users\\:batchGet', () =>
        HttpResponse.json({ code: 'internal' }, { status: 500 }),
      ),
    );
    await properties(tom.id);
    // The query may flip back to loading while it retries, so name and text are checked together.
    await waitFor(() => {
      expect(
        screen.getByRole('button', { name: 'Set assignee: Name unavailable' }),
      ).toHaveTextContent('Name unavailable');
    });
  });
});

async function bare() {
  seedTaskRows(1, {
    assignee_id: null,
    labels: [],
    due_date: null,
    parent: null,
  });
  await openTasks('/tasks/T-1', client, true);
}

describe('Task properties rows (compact, click to edit)', { timeout: 15_000 }, () => {
  it('lists the rows with icons, no boxed select, and empty values as actions', async () => {
    await bare();
    const region = await screen.findByLabelText('Task properties');
    expect([...region.querySelectorAll('dt')].map((label) => label.textContent)).toEqual([
      'Status',
      'Priority',
      'Assignee',
      'Type',
      'Tags',
      'Due date',
      'Parent',
      'Visibility',
    ]);
    for (const name of ['Set tags: Add label', 'Set due: Add due date', 'Set parent: Set parent'])
      expect(await within(region).findByRole('button', { name })).toBeVisible();
    expect(within(region).queryByText('No tags')).toBeNull();
    expect(region.querySelector('svg')).not.toBeNull();
    expect(region.querySelector('[aria-haspopup="listbox"], select')).toBeNull();
    for (const button of within(region).getAllByRole('button', { name: /^Set / }))
      expect(button).not.toHaveClass('shadow-none', 'justify-between');
  });

  it('shows shortcut hints only for bindings that exist', async () => {
    await bare();
    const region = await screen.findByLabelText('Task properties');
    const hints = [...region.querySelectorAll('kbd')].map((hint) => hint.textContent);
    expect(hints).toEqual(['S', 'P', 'A', 'T', 'L', 'D', '⇧P']);
  });

  it('opens the shared picker in a popover from a row click', async () => {
    await bare();
    const region = await screen.findByLabelText('Task properties');
    await userEvent
      .setup()
      .click(await within(region).findByRole('button', { name: /^Set status:/ }));
    expect(await screen.findByRole('listbox', { name: 'Change status to…' })).toBeVisible();
  });
});

describe('Task properties label in name (WCAG 2.5.3)', { timeout: 15_000 }, () => {
  it('keeps every property button’s visible text in its accessible name', async () => {
    await properties(tom.id, 'page', [
      { id: 'l1', name: 'demo', color: '' },
      { id: 'l2', name: 'launch', color: '' },
    ]);
    const region = await screen.findByLabelText('Task properties');
    const buttons = await within(region).findAllByRole('button', { name: /^Set / });
    expect(buttons.length).toBeGreaterThanOrEqual(7);
    for (const button of buttons) {
      const clone = button.cloneNode(true) as HTMLElement;
      clone.querySelectorAll('.sr-only').forEach((node) => {
        node.remove();
      });
      const visible = clone.textContent.replace(/\s+/g, ' ').trim();
      const named = within(region).getAllByRole('button', {
        name: (name) => name.includes(visible),
      });
      expect(named, `accessible name must contain "${visible}"`).toContain(button);
    }
    expect(
      within(region).getByRole('button', { name: /^Set tags: demo,? launch$/u }),
    ).toBeVisible();
    expect(await runAxe(region)).toEqual([]);
  });

  it('keeps only the visible value inside each property button', async () => {
    await properties(tom.id, 'page', [
      { id: 'l1', name: 'demo', color: '' },
      { id: 'l2', name: 'launch', color: '' },
    ]);
    const region = await screen.findByLabelText('Task properties');
    const status = await within(region).findByRole('button', { name: 'Set status: To do' });
    expect(status.textContent.trim()).toBe('To do');
    const labels = within(region).getByRole('button', { name: /^Set tags: demo,? launch$/u });
    expect(labels.textContent.replace(/\s+/g, ' ').trim()).toBe('demo launch');
    for (const button of within(region).getAllByRole('button', { name: /^Set / })) {
      expect(button.textContent, button.textContent).not.toMatch(/Set \w+:/u);
    }
  });

  describe('Tags row', () => {
    it('has no Project row (PJ8d)', async () => {
      await bare();
      const region = await screen.findByLabelText('Task properties');
      expect(within(region).queryByText('Project', { exact: true })).toBeNull();
      expect(within(region).queryByRole('button', { name: /^Set project/ })).toBeNull();
    });

    it('uses the Tags wording and the tag combobox for labels', async () => {
      const user = userEvent.setup();
      await bare();
      const region = await screen.findByLabelText('Task properties');
      expect(within(region).getByText('Tags', { exact: true })).toBeVisible();
      expect(within(region).queryByText('Labels', { exact: true })).toBeNull();
      await user.click(await within(region).findByRole('button', { name: /^Set tags:/ }));
      expect(await screen.findByRole('combobox', { name: 'Change tags…' })).toBeVisible();
      expect(screen.queryByRole('textbox', { name: 'New label' })).toBeNull();
    });
  });
});
