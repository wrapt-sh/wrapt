import { ApiError } from '@wrapt/api-client/query';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { EditorHostServices, RichTextEditorProps } from '@wrapt/editor';
import { describe, expect, it, vi } from 'vitest';
import { labelsQuery, typesQuery } from '../api';
import { NewTaskDialogView, type NewTaskUpload } from './NewTaskDialogView';
import { storyTypes, storyViewer } from './story-data';
import type { NewTaskPrefill } from '../hooks/task-search';
import type { CreateTask } from '../types';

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

/** The workspace project of the switcher, set per test. */
const workspace = vi.hoisted(() => ({ project: undefined as { name: string } | undefined }));

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  useCurrentProject: () => workspace.project,
  useAllPeople: () => ({ data: undefined }),
  useWriteState: () => ({ disabled: false, label: undefined }),
  usePeopleLookup: () => ({
    people: new Map([['person-2', { display_name: 'Tom Becker' }]]),
    isLoading: false,
  }),
}));

const services: EditorHostServices = {
  searchRefs: () => Promise.resolve([]),
  searchPeople: () => Promise.resolve([]),
  renderChip: (ref) => <span>{ref}</span>,
  openRef: () => undefined,
};

/** The window on its own, so a prefill that no screen link produces can be tested. */
function renderView(
  prefill: NewTaskPrefill,
  options: {
    created?: { key: string } | undefined;
    upload?: NewTaskUpload;
    onCreate?: (body: CreateTask, key: string) => Promise<{ key: string } | undefined>;
    onClose?: () => void;
  } = {},
) {
  const onCreate = vi.fn<(body: CreateTask, key: string) => Promise<{ key: string } | undefined>>(
    options.onCreate ?? (() => Promise.resolve(options.created)),
  );
  const onClose = vi.fn(options.onClose);
  const upload = vi.fn<NewTaskUpload>(options.upload ?? (() => Promise.resolve()));
  const client = new QueryClient({
    defaultOptions: { queries: { staleTime: Infinity, retry: false } },
  });
  client.setQueryData(typesQuery().queryKey, storyTypes);
  client.setQueryData(labelsQuery().queryKey, []);
  render(
    <QueryClientProvider client={client}>
      <NewTaskDialogView
        types={storyTypes}
        labels={[]}
        viewer={{ id: storyViewer.id, name: storyViewer.name }}
        seen={['person-2']}
        prefill={prefill}
        services={services}
        onCreate={onCreate}
        upload={upload}
        onClose={onClose}
      />
    </QueryClientProvider>,
  );
  return { onCreate, onClose, upload };
}

async function readyDialog() {
  await screen.findByRole('textbox', { name: 'Title' });
  return screen.getByRole('dialog', { name: 'New task' });
}

describe('New task dialog view (prefill)', { timeout: 15_000 }, () => {
  it('carries a prefilled status, assignee, visibility, parent and custom values', async () => {
    const user = userEvent.setup();
    const { onCreate } = renderView({
      title: 'Carried',
      status: 'backlog',
      assignee_id: 'person-2',
      visibility: 'restricted',
      parent: 'T-2',
    });
    const dialog = await readyDialog();
    expect(within(dialog).getByText(/Sub-task of/)).toHaveTextContent('Sub-task of T-2');
    expect(within(dialog).queryByRole('combobox', { name: 'Kind' })).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(onCreate).toHaveBeenCalledTimes(1);
    });
    expect(onCreate.mock.calls[0]?.[0]).toMatchObject({
      status: 'backlog',
      assignee_id: 'person-2',
      visibility: 'restricted',
      principals: ['person-1'],
      parent: 'T-2',
      custom: {}, // values of fields the type does not define are dropped
    });
  });

  it('keeps a prefilled description', async () => {
    renderView({ title: 'From a note', description_md: 'From [[N-4]]' });
    const dialog = await readyDialog();
    expect(await within(dialog).findByRole('textbox', { name: 'Description' })).toHaveValue(
      'From [[N-4]]',
    );
  });

  it('has no Project pill and sends no project_id (PJ8d)', async () => {
    const user = userEvent.setup();
    const { onCreate } = renderView({ title: 'No project' });
    const dialog = await readyDialog();
    expect(within(dialog).queryByRole('button', { name: /^Project/ })).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(onCreate).toHaveBeenCalledTimes(1);
    });
    expect(onCreate.mock.calls[0]?.[0]).not.toHaveProperty('project_id');
  });

  it('names the workspace project of the switcher in the header, when there is one', async () => {
    workspace.project = { name: 'Acme' };
    renderView({});
    const dialog = await readyDialog();
    expect(within(dialog).getByText('Acme')).toBeVisible();
    workspace.project = undefined;
  });
});

const file = (name: string) => new File(['x'], name, { type: 'text/plain' });

describe('New task dialog view (compact window)', { timeout: 15_000 }, () => {
  it('shows each pill with its value, or its name when empty, and opens a picker', async () => {
    const user = userEvent.setup();
    const { onCreate } = renderView({ title: 'Pills' });
    const dialog = await readyDialog();
    expect(within(dialog).getByRole('button', { name: 'Status: To do' })).toHaveTextContent(
      'To do',
    );
    expect(within(dialog).getByRole('button', { name: 'Priority: No priority' })).toHaveTextContent(
      'Priority',
    );
    expect(within(dialog).getByRole('button', { name: 'Assignee: Unassigned' })).toHaveTextContent(
      'Assignee',
    );
    expect(within(dialog).getByRole('button', { name: 'Type: Development' })).toBeVisible();
    expect(within(dialog).getByRole('button', { name: 'Tags: none' })).toHaveTextContent('Tags');
    await user.click(within(dialog).getByRole('button', { name: 'Priority: No priority' }));
    await user.click(await screen.findByRole('option', { name: /^High/ }));
    expect(within(dialog).getByRole('button', { name: 'Priority: High' })).toHaveTextContent(
      'High',
    );
    await user.click(within(dialog).getByRole('button', { name: 'Assignee: Unassigned' }));
    await user.click(await screen.findByRole('option', { name: /^Tom Becker/ }));
    await user.click(within(dialog).getByRole('button', { name: 'Status: To do' }));
    await user.click(await screen.findByRole('option', { name: /^In progress/ }));
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(onCreate).toHaveBeenCalledTimes(1);
    });
    expect(onCreate.mock.calls[0]?.[0]).toMatchObject({
      priority: 'high',
      assignee_id: 'person-2',
      status: 'in_progress',
      mode: 'create',
    });
  });

  it('offers no suggested or canceled status unless the prefill carries it', async () => {
    const user = userEvent.setup();
    renderView({ title: 'A' });
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('button', { name: 'Status: To do' }));
    await screen.findByRole('option', { name: /^Backlog/ });
    expect(screen.queryByRole('option', { name: /^Suggested/ })).toBeNull();
    expect(screen.queryByRole('option', { name: /^Canceled/ })).toBeNull();
  });

  it('keeps a prefilled canceled status choosable', async () => {
    const user = userEvent.setup();
    renderView({ title: 'A', status: 'canceled', cancel_reason: 'duplicate' });
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('button', { name: 'Status: Canceled' }));
    expect(await screen.findByRole('option', { name: /^Canceled/ })).toBeVisible();
  });

  it('closes an open picker with Escape before the window', async () => {
    const user = userEvent.setup();
    const { onClose } = renderView({ title: 'A' });
    const dialog = await readyDialog();
    const pill = within(dialog).getByRole('button', { name: 'Priority: No priority' });
    expect(pill).toHaveAttribute('aria-haspopup');
    await user.click(pill);
    await screen.findByRole('option', { name: /^High/ });
    // Escape reaches the picker's filter, as it does once the popover has moved focus there.
    await user.click(screen.getByRole('combobox', { name: 'Change priority to…' }));
    await user.keyboard('{Escape}');
    await waitFor(
      () => {
        expect(screen.queryByRole('listbox')).toBeNull();
      },
      { timeout: 5000 },
    );
    expect(onClose).not.toHaveBeenCalled();
    await user.keyboard('{Escape}');
    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1);
    });
  });

  it('keeps the due date behind the ... pill', async () => {
    const user = userEvent.setup();
    renderView({ title: 'A', due_date: '2026-11-05' });
    const dialog = await readyDialog();
    expect(within(dialog).queryByRole('button', { name: /^Due date/ })).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: /^More properties/ }));
    expect(await screen.findByRole('option', { name: /^Today/ })).toBeVisible();
  });

  it('has no Save as draft', async () => {
    renderView({});
    const dialog = await readyDialog();
    expect(within(dialog).queryByRole('button', { name: /draft/i })).toBeNull();
  });

  it('shows a 422 field error next to its pill and the failure alert', async () => {
    const user = userEvent.setup();
    renderView(
      { title: 'A' },
      {
        onCreate: () =>
          Promise.reject(
            new ApiError({
              kind: 'validation',
              status: 422,
              problem: {
                type: '/problems/validation',
                title: 'Invalid',
                status: 422,
                code: 'validation_failed',
                errors: [
                  { pointer: '/priority', code: 'invalid', message: 'Priority is invalid.' },
                ],
              },
            }),
          ),
      },
    );
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    expect(await within(dialog).findByText('Priority is invalid.')).toBeVisible();
  });

  it('queues attachments locally, creates once, then uploads each file to the created key', async () => {
    const user = userEvent.setup();
    const { onCreate, upload, onClose } = renderView(
      { title: 'With files' },
      { created: { key: 'T-9' } },
    );
    const dialog = await readyDialog();
    await user.upload(within(dialog).getByLabelText('Choose files'), [
      file('a.txt'),
      file('b.txt'),
    ]);
    expect(upload).not.toHaveBeenCalled();
    expect(within(dialog).getByText('a.txt')).toBeVisible();
    await user.click(within(dialog).getByRole('button', { name: 'Remove b.txt' }));
    expect(within(dialog).queryByText('b.txt')).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1);
    });
    expect(onCreate).toHaveBeenCalledTimes(1);
    expect(upload).toHaveBeenCalledTimes(1);
    expect(upload.mock.calls[0]?.[0].name).toBe('a.txt');
    expect(upload.mock.calls[0]?.[1]).toBe('T-9');
  });

  it('retries a failed upload without creating a second task', async () => {
    const user = userEvent.setup();
    let attempts = 0;
    const { onCreate, upload, onClose } = renderView(
      { title: 'Flaky' },
      {
        created: { key: 'T-9' },
        upload: () => {
          attempts += 1;
          return attempts === 1 ? Promise.reject(new Error('network')) : Promise.resolve();
        },
      },
    );
    const dialog = await readyDialog();
    await user.upload(within(dialog).getByLabelText('Choose files'), file('a.txt'));
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await user.click(await within(dialog).findByRole('button', { name: 'Retry upload of a.txt' }));
    await waitFor(() => {
      expect(onClose).toHaveBeenCalledTimes(1);
    });
    expect(upload).toHaveBeenCalledTimes(2);
    expect(onCreate).toHaveBeenCalledTimes(1);
  });

  it('never creates a second task from the footer after a partial upload failure', async () => {
    const user = userEvent.setup();
    const { onCreate, onClose } = renderView(
      { title: 'Flaky' },
      { created: { key: 'T-9' }, upload: () => Promise.reject(new Error('network')) },
    );
    const dialog = await readyDialog();
    await user.upload(within(dialog).getByLabelText('Choose files'), file('a.txt'));
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await within(dialog).findByRole('button', { name: 'Retry upload of a.txt' });
    expect(within(dialog).queryByRole('button', { name: 'Create task' })).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Done' }));
    expect(onCreate).toHaveBeenCalledTimes(1);
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('drops the queue on close and clears it on Create more', async () => {
    const user = userEvent.setup();
    const closed = renderView({ title: 'A' }, { created: { key: 'T-9' } });
    const dialog = await readyDialog();
    await user.upload(within(dialog).getByLabelText('Choose files'), file('a.txt'));
    await user.click(within(dialog).getByRole('button', { name: 'Close' }));
    expect(closed.onClose).toHaveBeenCalled();
    expect(closed.upload).not.toHaveBeenCalled();
  });

  it('clears the queue and keeps the window with Create more', async () => {
    const user = userEvent.setup();
    const { upload, onClose } = renderView({ title: 'A' }, { created: { key: 'T-9' } });
    const dialog = await readyDialog();
    await user.click(within(dialog).getByRole('checkbox', { name: 'Create more' }));
    await user.upload(within(dialog).getByLabelText('Choose files'), file('a.txt'));
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(upload).toHaveBeenCalledTimes(1);
    });
    await waitFor(() => {
      expect(within(dialog).queryByText('a.txt')).toBeNull();
    });
    expect(within(dialog).getByRole('textbox', { name: 'Title' })).toHaveValue('');
    expect(onClose).not.toHaveBeenCalled();
  });

  it('creates with Command+Enter from the description', async () => {
    const user = userEvent.setup();
    const { onCreate } = renderView({ title: 'Quick' });
    const dialog = await readyDialog();
    const description = await within(dialog).findByRole('textbox', { name: 'Description' });
    expect(description).toHaveAttribute('data-preset', 'description');
    await user.click(description);
    await user.keyboard('{Meta>}{Enter}{/Meta}');
    await waitFor(() => {
      expect(onCreate).toHaveBeenCalledTimes(1);
    });
  });
});
