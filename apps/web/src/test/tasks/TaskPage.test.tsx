import { act, fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { onlineManager } from '@tanstack/react-query';
import { delay, http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { runAxe } from '@/test/axe';
import { mockFiles } from '@/mocks/files';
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
afterEach(() => {
  server.resetHandlers();
  stopTasksWorld();
});
let client: ReturnType<typeof tasksWorld>;
beforeEach(() => {
  client = tasksWorld();
});

async function ready(key = 'T-1', withShellApi = false) {
  await openTasks(`/tasks/${key}`, client, withShellApi);
  await screen.findByRole('button', { name: 'Edit description' });
  return screen.getByRole('region', { name: `Task ${key}` });
}
/** Opens a property's shared picker from the sidebar and clicks one choice. */
async function pick(property: string, choice: string, role: 'option' | 'button' = 'option') {
  const user = userEvent.setup();
  await user.click(
    screen.getByRole('button', { name: new RegExp(`^Set ${property.toLowerCase()}:`) }),
  );
  const escaped = choice.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  await user.click(await screen.findByRole(role, { name: new RegExp(`^${escaped}(\\s|$)`) }));
}

describe('Task page and commands (C1)', { timeout: 15_000 }, () => {
  it('shows another uploader’s identity name in the live panel (M4)', async () => {
    const other = MOCK_USERS[1];
    if (!other) throw new Error('Missing other uploader fixture');
    const id = crypto.randomUUID();
    mockFiles.items.set(id, {
      id,
      owner_ref: 'T-1',
      purpose: 'attachment',
      filename: 'review.txt',
      content_type: 'text/plain',
      size_bytes: 5,
      sha256: null,
      status: 'ready',
      legal_hold: false,
      created_at: new Date().toISOString(),
      created_by: other.user.id,
      agent_ref: null,
      content_url: `/api/v1/files/${id}/content`,
    });
    const panel = await ready();
    const file = within(panel).getByText('review.txt').parentElement;
    if (!file) throw new Error('Missing attachment row');
    expect(within(file).getByText(other.user.display_name)).toBeVisible();
    expect(file).not.toHaveTextContent('Unknown person');
    expect(file).not.toHaveTextContent(other.user.id);
  });
  it('renders the header, title, properties and ordered sections with shell comments', async () => {
    // The shared mock resolver does not route T refs for comments yet; exercise the SDK with a readable subject.
    server.use(
      http.get('/api/v1/comments', ({ request }) => {
        expect(new URL(request.url).searchParams.get('subject')).toBe('T-1');
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    const panel = await ready('T-1', true);
    expect(within(panel).getByRole('heading', { name: 'Prepare the product demo' })).toBeVisible();
    expect(within(panel).getByText('T-1')).toBeVisible();
    expect(within(panel).getAllByText('Development').length).toBeGreaterThan(0);
    for (const name of [
      'Status',
      'Priority',
      'Assignee',
      'Type',
      'Tags',
      'Due date',
      'Parent',
      'Visibility',
    ])
      expect(within(panel).getByText(name, { exact: true })).toBeVisible();
    expect(within(panel).getByText(/^Created /)).toHaveTextContent(/^Created \w+ \d+ by /);
    expect(within(panel).getByText(/^Updated/)).toBeVisible();
    await within(panel).findByRole('heading', { name: 'Activity' });
    expect([...panel.querySelectorAll('dl dt')].map((label) => label.textContent)).toEqual([
      'Status',
      'Priority',
      'Assignee',
      'Type',
      'Tags',
      'Due date',
      'Parent',
      'Visibility',
    ]);
    expect([...panel.querySelectorAll('section[id]')].map((section) => section.id)).toEqual([
      'details',
      'resources',
      'relations',
      'pull-requests',
      'suggestion',
      'description',
      'sub-tasks',
      'activity',
    ]);
    for (const id of [
      'details',
      'description',
      'sub-tasks',
      'resources',
      'relations',
      'pull-requests',
      'suggestion',
      'attachments',
      'comments',
    ])
      expect(panel.querySelector(`#${id}`)).toBeInTheDocument();
    expect(await within(panel).findByRole('button', { name: /^Comment/ })).toBeVisible();
    expect(await runAxe(panel)).toEqual([]);
  });

  it.each([
    ['T-11', 'Restricted'],
    ['T-8', 'Suggested'],
  ])('shows %s header metadata after the full read', async (key, label) => {
    const panel = await ready(key);
    expect(within(panel).getAllByText(label).length).toBeGreaterThan(0);
    if (key === 'T-11')
      expect(within(panel).getByRole('img', { name: 'Restricted' })).toBeVisible();
  });

  it('uses a summary placeholder with skeletons for fields absent from list rows', async () => {
    seedTaskRows(2);
    const { router } = await openTasks('/tasks', client);
    await screen.findByRole('link', { name: 'Task 1' });
    server.use(
      http.get('/api/v1/tasks/T-1', async () => {
        await delay(700);
        return HttpResponse.json(mockTasks.items.get('T-1'));
      }),
    );
    await act(() => router.navigate({ to: '/tasks/$key', params: { key: 'T-1' } }));
    expect(await screen.findByRole('heading', { name: 'Task 1' })).toBeVisible();
    for (const name of [
      'Loading description',
      'Loading visibility',
      'Loading created date',
      'Loading source',
      'Loading suggestion',
    ])
      expect(screen.getByRole('status', { name })).toBeInTheDocument();
    await screen.findByRole('button', { name: 'Edit description' });
    expect(screen.queryByRole('status', { name: 'Loading visibility' })).toBeNull();
  });

  it.each([404, 403])('handles a %s read without leaking cached task contents', async (status) => {
    server.use(
      http.get('/api/v1/tasks/T-1', () =>
        HttpResponse.json(
          { code: status === 404 ? 'not_found' : 'forbidden', status, title: 'Unavailable' },
          { status },
        ),
      ),
    );
    await openTasks('/tasks/T-1', client);
    expect(
      await screen.findByRole('heading', {
        name: status === 404 ? 'Not found' : 'T-1 · no access',
      }),
    ).toBeVisible();
    expect(screen.queryByText('Prepare the product demo')).toBeNull();
  });

  it('retries both the entity and aggregate watch after the service becomes available', async () => {
    mockTasks.enabled = false;
    await openTasks('/tasks/T-1', client);
    await screen.findByRole('heading', { name: 'Could not load task' });
    mockTasks.enabled = true;
    await userEvent.setup().click(screen.getByRole('button', { name: 'Retry' }));
    expect(await screen.findByRole('region', { name: 'Task T-1' })).toBeVisible();
  });

  it('renames inline and preserves the draft when a remote title arrives, offering the new value', async () => {
    const panel = await ready();
    const user = userEvent.setup();
    await user.click(
      within(panel)
        .getByRole('heading', { name: 'Prepare the product demo' })
        .querySelector('button') as HTMLElement,
    );
    const input = within(panel).getByRole('textbox', { name: 'Title' });
    fireEvent.change(input, { target: { value: 'My draft' } });
    Object.assign(mockTasks.items.get('T-1') ?? {}, { title: 'Remote title', version: 2 });
    await act(() => client.invalidateQueries({ predicate: (q) => q.queryKey[0] === 'tasks' }));
    expect(input).toHaveValue('My draft');
    expect(
      await within(panel).findByRole('button', { name: 'Use new title: Remote title' }),
    ).toBeVisible();
    await user.click(within(panel).getByRole('button', { name: 'Save title' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.title).toBe('My draft');
    });
    expect(mockTasks.writes[0]?.ifMatch).toBeNull();
  });

  it('offers contextual commands and a status sub-page in the palette', async () => {
    await ready();
    const user = userEvent.setup();
    await user.keyboard('{Meta>}k{/Meta}');
    await user.type(await screen.findByRole('combobox', { name: 'Search or run a command' }), '>');
    for (const name of ['Set status…', 'Assign to me', 'Copy key', 'Copy branch name'])
      expect(await screen.findByRole('option', { name: new RegExp(name) })).toBeVisible();
    await user.click(screen.getByRole('option', { name: /Set status…/ }));
    await user.click(await screen.findByRole('option', { name: /In progress/ }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.status).toBe('in_progress');
    });
    // The mock write is recorded before the client commits it. Settle the command and its
    // dialog before the next test replaces the world used by the pending mutation.
    await waitFor(() => {
      expect(client.isMutating()).toBe(0);
      expect(screen.queryByRole('dialog')).toBeNull();
    });
  });
});

describe('Task page properties (C2)', { timeout: 15_000 }, () => {
  it.each([
    ['Status', 'In review', 'status', 'in_review'],
    ['Priority', 'High', 'priority', 'high'],
    ['Assignee', 'No assignee', 'assignee_id', null],
    ['Type', 'Marketing', 'type', 'mkt'],
  ] as const)(
    'optimistically patches %s without If-Match',
    async (property, choice, field, value) => {
      const panel = await ready();
      mockTasks.delayMs = 600;
      await pick(property, choice);
      expect(
        within(panel).getByRole('button', { name: new RegExp(`^Set ${property.toLowerCase()}:`) }),
      ).toHaveTextContent(choice);
      expect(mockTasks.items.get('T-1')?.[field]).not.toBe(value);
      await waitFor(() => {
        expect(mockTasks.items.get('T-1')?.[field]).toBe(value);
      });
      expect(mockTasks.writes[0]?.ifMatch).toBeNull();
    },
  );

  it.each([
    ["Won't do", 'wont_do'],
    ['Duplicate', 'duplicate'],
    ['Obsolete', 'obsolete'],
  ])('requires Canceled reason %s', async (label, reason) => {
    await ready();
    await pick('Status', 'Canceled');
    expect(mockTasks.writes).toHaveLength(0);
    await userEvent.setup().click(await screen.findByRole('option', { name: label }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.cancel_reason).toBe(reason);
    });
  });

  it('sets and clears due and parent through the shared pickers', async () => {
    seedTaskRows(2);
    await ready();
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: /^Set due:/ }));
    await user.click(await screen.findByRole('option', { name: /^Tomorrow/ }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.due_date).toMatch(/^\d{4}-\d{2}-\d{2}$/);
    });
    await pick('Due', 'No due date');
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.due_date).toBeNull();
    });
    await user.click(screen.getByRole('button', { name: /^Set parent:/ }));
    await user.type(await screen.findByRole('textbox', { name: 'Find parent task' }), 'Task 2');
    await user.click(await screen.findByRole('button', { name: 'T-2 Task 2' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.parent).toBe('T-2');
    });
    await pick('Parent', 'No parent', 'button');
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.parent).toBeNull();
    });
  });

  it('shows pending LabelRefs for tags, creates a name, uses its real id and rolls back a refusal', async () => {
    const panel = await ready();
    const user = userEvent.setup();
    async function label(name: string) {
      await user.click(within(panel).getByRole('button', { name: /^Set tags:/ }));
      await user.type(await screen.findByRole('combobox', { name: 'Change tags…' }), name);
      await user.click(await screen.findByRole('option', { name: `Create tag "${name}"` }));
      await user.keyboard('{Escape}');
    }
    mockTasks.delayMs = 600;
    await label('Launch');
    expect(within(panel).getByRole('button', { name: /^Set tags:/ })).toHaveTextContent('Launch');
    expect(mockTasks.labels.some((l) => l.name === 'Launch')).toBe(false);
    await waitFor(() => {
      expect(
        mockTasks.items
          .get('T-1')
          ?.labels.some((l) => l.name === 'Launch' && !l.id.startsWith('pending:')),
      ).toBe(true);
    });
    expect(mockTasks.writes[0]?.body).toEqual({ labels: ['Product', 'Launch'] });
    mockTasks.failWrites = { status: 422, times: 1 };
    await label('Refused');
    expect(within(panel).getByRole('button', { name: /^Set tags:/ })).toHaveTextContent('Refused');
    await waitFor(() =>
      expect(within(panel).getByRole('button', { name: /^Set tags:/ })).not.toHaveTextContent(
        'Refused',
      ),
    );
  });

  it('prompts to close open sub-tasks and uses one batch command for the children', async () => {
    await ready();
    await pick('Status', 'Done');
    const prompt = await screen.findByRole('dialog', { name: 'Also mark 1 sub-tasks done?' });
    await userEvent
      .setup()
      .click(within(prompt).getByRole('button', { name: 'Mark sub-tasks done' }));
    await waitFor(() => {
      expect(mockTasks.items.get('T-10')?.status).toBe('done');
    });
    expect(mockTasks.items.get('T-1')?.status).toBe('done');
    expect(mockTasks.writes.filter((w) => w.path.endsWith(':batchUpdate'))).toHaveLength(1);
  });

  it('does not count canceled children as open when completing a parent', async () => {
    Object.assign(mockTasks.items.get('T-10') ?? {}, {
      status: 'canceled',
      cancel_reason: 'wont_do',
    });
    await ready();
    await pick('Status', 'Done');
    await waitFor(() => {
      expect(mockTasks.items.get('T-1')?.status).toBe('done');
    });
    expect(screen.queryByRole('dialog', { name: /Also mark/ })).toBeNull();
  });

  it('refreshes aggregates through a list-keyed full read even at the same entity version', async () => {
    const panel = await ready();
    expect(within(panel).getByText('Blocked')).toBeVisible();
    const blocker = mockTasks.items.get('T-2');
    if (blocker) blocker.status = 'done';
    await act(() =>
      client.invalidateQueries({
        predicate: (q) => q.queryKey[0] === 'tasks' && q.queryKey[1] === 'list',
      }),
    );
    await waitFor(() => {
      expect(within(panel).queryByText('Blocked')).toBeNull();
    });
    expect(
      client
        .getQueryCache()
        .getAll()
        .some(
          (q) =>
            q.queryKey[1] === 'list' &&
            JSON.stringify(q.queryKey[3]) === JSON.stringify({ task: 'T-1' }) &&
            q.getObserversCount() > 0,
        ),
    ).toBe(true);
  });

  it('disables edits offline with the write-guard reason', async () => {
    const panel = await ready();
    act(() => {
      onlineManager.setOnline(false);
    });
    await waitFor(() =>
      expect(within(panel).getByRole('button', { name: /^Set status:/ })).toBeDisabled(),
    );
    expect(within(panel).getByText('Offline')).toBeVisible();
  });
});
