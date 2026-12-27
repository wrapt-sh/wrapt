import { fireEvent, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { RichTextEditorProps } from '@wrapt/editor';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  handlers,
  mockTasks,
  openTasks,
  seedTaskRows,
  stopTasksWorld,
  tasksWorld,
} from '@/test/tasks-app';
import { runAxe } from '@/test/axe';
import { onlineManager } from '@tanstack/react-query';

vi.mock('@wrapt/editor', () => ({
  RichTextEditor: (props: RichTextEditorProps) => (
    <textarea
      aria-label={props.ariaLabel}
      data-preset={props.preset}
      placeholder={props.placeholder}
      value={props.value}
      onChange={(event) => {
        props.onChange?.(event.target.value);
      }}
      onKeyDown={(event) => {
        if (event.metaKey && event.key === 'Enter') {
          event.preventDefault();
          props.onSubmit?.(event.currentTarget.value);
        }
      }}
    />
  ),
}));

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

async function choose(dialog: HTMLElement, label: string, option: string) {
  const user = userEvent.setup();
  await user.click(within(dialog).getByRole('button', { name: new RegExp(`^${label}:`) }));
  const escaped = option.replace(/[.*+?^${}()|[\]\\/]/g, '\\$&');
  await user.click(await screen.findByRole('option', { name: new RegExp(`^${escaped}(\\s|$)`) }));
  // The next pill click is swallowed while this picker is still closing.
  await waitFor(() => {
    expect(screen.queryByRole('listbox')).not.toBeInTheDocument();
  });
}

async function readyDialog() {
  await screen.findByRole('textbox', { name: 'Title' });
  return screen.getByRole('dialog', { name: 'New task' });
}

describe('New task dialog (compact window)', { timeout: 15_000 }, () => {
  it('opens with C and ?new=1, focuses Title, and removes the URL flag on close', async () => {
    const user = userEvent.setup();
    const { router } = await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await waitFor(() =>
      expect(within(dialog).getByRole('textbox', { name: 'Title' })).toHaveFocus(),
    );
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(router.state.location.search.new).toBeUndefined();
    await user.keyboard('c');
    expect(await screen.findByRole('dialog', { name: 'New task' })).toBeVisible();
  });

  it.each([
    ['a picker', /^Priority:/, () => screen.findByRole('listbox')],
    [
      'a popover',
      /^Tags:/,
      () =>
        waitFor(() => {
          const el = document.querySelector<HTMLElement>('[data-slot="popover-content"]');
          if (!el) throw new Error('popover not open');
          return el;
        }),
    ],
  ])('Escape closes only %s, a second Escape closes the window', async (_kind, pill, opened) => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('button', { name: pill }));
    const picker = await opened();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(picker).not.toBeInTheDocument();
    });
    expect(screen.getByRole('dialog', { name: 'New task' })).toBeVisible();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(screen.queryByRole('dialog', { name: 'New task' })).toBeNull();
    });
  });

  it('orders the fields title, description, then the pills Status to Tags and the more pill, with no Project pill', async () => {
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await within(dialog).findByRole('textbox', { name: 'Description' });
    const fields = [
      within(dialog).getByRole('textbox', { name: 'Title' }),
      within(dialog).getByRole('textbox', { name: 'Description' }),
      within(dialog).getByRole('button', { name: /^Status:/ }),
      within(dialog).getByRole('button', { name: /^Priority:/ }),
      within(dialog).getByRole('button', { name: /^Assignee:/ }),
      within(dialog).getByRole('button', { name: /^Type:/ }),
      within(dialog).getByRole('button', { name: /^Tags:/ }),
      within(dialog).getByRole('button', { name: /^More properties/ }),
    ];
    fields.slice(1).forEach((field, index) => {
      const previous = fields[index];
      expect(previous?.compareDocumentPosition(field) ?? 0).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
    });
    for (const name of ['Visibility', 'Parent', 'Project'])
      expect(within(dialog).queryByRole('button', { name: new RegExp(`^${name}`) })).toBeNull();
    expect(within(dialog).queryByRole('checkbox', { name: 'Product' })).toBeNull();
    expect(within(dialog).queryByRole('textbox', { name: 'Component' })).toBeNull();
  });

  it('shows the attach button, Create more and the ⌘↵ hint in the footer (mockup)', async () => {
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    expect(within(dialog).getByRole('checkbox', { name: 'Create more' })).toBeVisible();
    expect(within(dialog).getByText('⌘↵')).toBeVisible();
    expect(within(dialog).getByRole('button', { name: 'Attach files' })).toBeVisible();
  });

  it('requires a title of at most 255 characters and creates with trimmed text', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    const title = within(dialog).getByRole('textbox', { name: 'Title' });
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    expect(title).toHaveAttribute('aria-invalid', 'true');
    expect(within(dialog).getByText('Title is required.')).toBeVisible();
    await waitFor(() => {
      expect(title).toHaveFocus();
    });
    fireEvent.change(title, { target: { value: 'x'.repeat(256) } });
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    expect(within(dialog).getByText('Use at most 255 characters.')).toBeVisible();
    expect(mockTasks.writes).toHaveLength(0);
    await user.clear(title);
    await user.type(title, '  Review the onboarding flow  ');
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(screen.queryByRole('dialog')).toBeNull();
    });
    expect(mockTasks.writes[0]?.body).toMatchObject({ title: 'Review the onboarding flow' });
  });

  it('starts empty with the placeholder for every type and never fills a template', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    const description = await within(dialog).findByRole('textbox', { name: 'Description' });
    expect(description).toHaveAttribute('data-preset', 'description');
    expect(description).toHaveAttribute('placeholder', 'Add a description…');
    for (const type of mockTasks.types.filter((t) => !t.archived_at)) {
      await choose(dialog, 'Type', type.label);
      expect(description).toHaveValue('');
    }
    await user.type(description, 'Keep my draft');
    await choose(dialog, 'Type', 'Development');
    expect(description).toHaveValue('Keep my draft');
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'Blank body');
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    expect(mockTasks.writes[0]?.body).toMatchObject({ description_md: 'Keep my draft' });
  });

  it('creates a blank description as an explicit empty string, not the type template', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'No template please');
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    expect(mockTasks.writes[0]?.body).toMatchObject({ description_md: '' });
    const created = [...mockTasks.items.values()].find((t) => t.title === 'No template please');
    expect(created?.description_md).toBe('');
  });

  it('submits due date, tags, type and priority with the defaults and no project_id', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'A planned task');
    await choose(dialog, 'Type', 'A/B test');
    await choose(dialog, 'Priority', 'High');
    await user.click(within(dialog).getByRole('button', { name: /^More properties/ }));
    await user.click(await screen.findByRole('option', { name: /^Today/ }));
    await user.click(within(dialog).getByRole('button', { name: /^Tags:/ }));
    await user.click(await screen.findByRole('option', { name: 'Product' }));
    await user.type(await screen.findByRole('combobox', { name: 'Change tags…' }), 'Launch');
    await user.click(await screen.findByRole('option', { name: 'Create tag "Launch"' }));
    await user.keyboard('{Escape}');
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    const body = mockTasks.writes[0]?.body as Record<string, unknown> | undefined;
    expect(body).toMatchObject({
      title: 'A planned task',
      type: 'ab',
      priority: 'high',
      due_date: expect.stringMatching(/^\d{4}-\d{2}-\d{2}$/) as string,
      labels: ['Product', 'Launch'],
      status: 'todo',
      visibility: 'org',
      parent: null,
      assignee_id: null,
    });
    expect(body).not.toHaveProperty('project_id');
  });

  it('submits a chosen status and assignee', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'Owned');
    await choose(dialog, 'Status', 'Backlog');
    await user.click(within(dialog).getByRole('button', { name: /^Assignee:/ }));
    await user.click(await screen.findByRole('option', { name: /^Me(\s|$)/ }));
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    expect(mockTasks.writes[0]?.body).toMatchObject({
      status: 'backlog',
      assignee_id: expect.any(String) as string,
    });
  });

  it('creates with Mod+Enter from the title and a pill, and Mod-Enter in the editor', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('checkbox', { name: 'Create more' }));
    const title = within(dialog).getByRole('textbox', { name: 'Title' });
    await user.type(title, 'From the title');
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    await waitFor(() => {
      expect(title).toHaveValue('');
    });
    await user.type(title, 'From a pill');
    within(dialog)
      .getByRole('button', { name: /^Priority:/ })
      .focus();
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(2);
    });
    await waitFor(() => {
      expect(title).toHaveValue('');
    });
    await user.type(title, 'From the description');
    await user.type(await within(dialog).findByRole('textbox', { name: 'Description' }), 'Body');
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(3);
    });
    expect(mockTasks.writes[2]?.body).toMatchObject({
      title: 'From the description',
      description_md: 'Body',
    });
  });

  it('Create more keeps the window open and resets only the title', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('checkbox', { name: 'Create more' }));
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'First task');
    await choose(dialog, 'Priority', 'High');
    const description = await within(dialog).findByRole('textbox', { name: 'Description' });
    await user.type(description, 'A considered draft');
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(() =>
      expect(within(dialog).getByRole('textbox', { name: 'Title' })).toHaveValue(''),
    );
    expect(description).toHaveValue('A considered draft');
    expect(within(dialog).getByRole('button', { name: 'Priority: High' })).toBeVisible();
    expect(within(dialog).getByRole('textbox', { name: 'Title' })).toHaveFocus();
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'Second task');
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(2);
    });
    expect(mockTasks.writes[0]?.body).toMatchObject({
      title: 'First task',
      description_md: 'A considered draft',
    });
    expect(mockTasks.writes[1]?.idempotencyKey).not.toBe(mockTasks.writes[0]?.idempotencyKey);
  });

  it('disables creation while offline and keeps the draft', async () => {
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    const title = within(dialog).getByRole('textbox', { name: 'Title' });
    await user.type(title, 'Offline draft');
    onlineManager.setOnline(false);
    await within(dialog).findByText('Offline');
    expect(within(dialog).getByRole('button', { name: 'Create task' })).toBeDisabled();
    expect(title).toBeDisabled();
    expect(title).toHaveValue('Offline draft');
    expect(mockTasks.writes).toHaveLength(0);
  });

  it('keeps one submission body and Idempotency-Key across retries while the title is edited', async () => {
    const defaults = client.getDefaultOptions();
    client.setDefaultOptions({
      ...defaults,
      mutations: { ...defaults.mutations, retryDelay: 300 },
    });
    mockTasks.failWrites = { status: 503, times: 1 };
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('checkbox', { name: 'Create more' }));
    const title = within(dialog).getByRole('textbox', { name: 'Title' });
    await user.type(title, 'Original');
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(1);
    });
    await user.type(title, ' edited');
    await waitFor(() => {
      expect(mockTasks.writes).toHaveLength(2);
    });
    const [first, retry] = mockTasks.writes;
    expect(retry?.idempotencyKey).toBe(first?.idempotencyKey);
    expect(retry?.body).toEqual(first?.body);
    expect(retry?.body).toMatchObject({ title: 'Original' });
    expect(title).toHaveValue('Original edited');
  });

  it('maps 422 pointers to the visible fields and shows the others in the alert', async () => {
    server.use(
      http.post('/api/v1/tasks', () =>
        HttpResponse.json(
          {
            code: 'validation_failed',
            status: 422,
            title: 'Invalid task',
            errors: [
              { pointer: '/title', message: 'Choose a clearer title.', code: 'invalid' },
              { pointer: '/due_date', message: 'Pick a future date.', code: 'invalid' },
              { pointer: '/priority', message: 'Choose a valid priority.', code: 'invalid' },
              { pointer: '/custom/component', message: 'Unknown component.', code: 'invalid' },
            ],
          },
          { status: 422 },
        ),
      ),
    );
    const user = userEvent.setup();
    await openTasks('/tasks?new=1', client);
    const dialog = await readyDialog();
    await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'Draft to keep');
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    expect(await within(dialog).findByText('Choose a clearer title.')).toBeVisible();
    expect(within(dialog).getByRole('textbox', { name: 'Title' })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
    expect(within(dialog).getByText('Pick a future date.')).toBeVisible();
    expect(within(dialog).getByText('Choose a valid priority.')).toBeVisible();
    expect(within(dialog).getByRole('button', { name: /^Priority:/ })).toHaveAttribute(
      'aria-invalid',
      'true',
    );
    expect(within(dialog).getByText(/Unknown component\./)).toBeVisible();
    expect(within(dialog).getByRole('textbox', { name: 'Title' })).toHaveValue('Draft to keep');
  });

  it.each([['/tasks', 'In review', 'Status', 'In review']])(
    'carries the status of the plus in %s / %s into the Status pill',
    async (url, group) => {
      seedTaskRows(2);
      const user = userEvent.setup();
      await openTasks(url, client);
      await user.click(await screen.findByRole('button', { name: `New task in ${group}` }));
      const dialog = await readyDialog();
      expect(within(dialog).getByRole('button', { name: 'Status: In review' })).toBeVisible();
      await user.type(within(dialog).getByRole('textbox', { name: 'Title' }), 'In a column');
      await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
      await waitFor(() => {
        expect(mockTasks.writes).toHaveLength(1);
      });
      expect(mockTasks.writes[0]?.body).toMatchObject({ status: 'in_review' });
    },
  );

  it('has no axe violations with the dialog open', async () => {
    await openTasks('/tasks?new=1', client);
    await screen.findByRole('dialog');
    await screen.findByRole('textbox', { name: 'Description' });
    expect(await runAxe(document.body)).toEqual([]);
  });
});
