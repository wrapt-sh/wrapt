import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { RichTextEditorProps } from '@wrapt/editor';
import type { ComponentProps } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { LinkFailed } from '../hooks/use-task-actions';
import NewTaskDialog from './NewTaskDialog';
import { storyTypes, storyViewer } from './story-data';

const notifyMock = vi.fn();
const createTask = vi.fn((body: unknown, key?: string) =>
  Promise.resolve({ key: 'T-9', body, idem: key }),
);

const uploadFile = vi.fn((options: { ownerRef: string; purpose: string }) =>
  Promise.resolve(options),
);
vi.mock('@wrapt/api-client/files', () => ({
  uploadFile: (options: { ownerRef: string; purpose: string }) => uploadFile(options),
}));

vi.mock('@wrapt/editor', () => ({
  RichTextEditor: (props: RichTextEditorProps) => (
    <textarea
      aria-label={props.ariaLabel}
      value={props.value}
      onChange={(event) => {
        props.onChange?.(event.target.value);
      }}
    />
  ),
}));
vi.mock('@/shell/sdk', () => ({
  EntityChip: () => null,
  invalidateQueries: () => Promise.resolve(),
  notify: (input: unknown) => {
    notifyMock(input);
  },
  searchPeople: () => Promise.resolve([]),
  usePeek: () => ({ open: vi.fn() }),
  useCurrentProject: () => undefined,
  usePeopleLookup: () => ({ people: new Map(), isLoading: false }),
  useShortcutScope: () => undefined,
  useWriteState: () => ({ disabled: false, label: '' }),
}));
vi.mock('@tanstack/react-router', () => ({ useNavigate: () => vi.fn() }));
vi.mock('../hooks/use-viewer-zone', () => ({ useViewerZone: () => 'UTC' }));
vi.mock('./TaskShortcut', () => ({ TaskShortcut: () => null }));
vi.mock('../api', () => ({
  typesQuery: () => ({ queryKey: ['t', 'types'], queryFn: () => Promise.resolve(storyTypes) }),
  labelsQuery: () => ({ queryKey: ['t', 'labels'], queryFn: () => Promise.resolve([]) }),
  taskQuery: (key: string) => ({ queryKey: ['t', 'task', key] }),
  createTask: (body: unknown, key?: string) => createTask(body, key),
  invalidateTasks: () => Promise.resolve(),
  taskFilesRequest: vi.fn(),
}));

beforeEach(() => {
  createTask.mockClear();
  notifyMock.mockClear();
});

function renderDialog(
  extra: Partial<ComponentProps<typeof NewTaskDialog>> = {},
  onClose: () => void = vi.fn(),
) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <NewTaskDialog
        prefill={{}}
        viewer={{ id: storyViewer.id, name: storyViewer.name }}
        seen={[]}
        onClose={onClose}
        {...extra}
      />
    </QueryClientProvider>,
  );
}

describe('New task dialog (create)', { timeout: 15_000 }, () => {
  it('creates a task without any project lookup or project_id (PJ8d)', async () => {
    const user = userEvent.setup();
    renderDialog();
    const title = await screen.findByRole('textbox', { name: 'Title' });
    await user.type(title, 'No project here');
    const dialog = screen.getByRole('dialog', { name: 'New task' });
    expect(within(dialog).queryByRole('button', { name: /^Project/ })).toBeNull();
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(createTask).toHaveBeenCalledTimes(1);
    });
    expect(createTask.mock.calls[0]?.[0]).toMatchObject({ title: 'No project here' });
    expect(createTask.mock.calls[0]?.[0]).not.toHaveProperty('project_id');
  });

  it('returns the created task key to the window for the attachment upload', async () => {
    const user = userEvent.setup();
    renderDialog();
    const title = await screen.findByRole('textbox', { name: 'Title' });
    await user.type(title, 'Keyed');
    await user.upload(screen.getByLabelText('Choose files'), new File(['x'], 'a.txt'));
    const dialog = screen.getByRole('dialog', { name: 'New task' });
    await user.click(within(dialog).getByRole('button', { name: 'Create task' }));
    await waitFor(() => {
      expect(uploadFile).toHaveBeenCalledTimes(1);
    });
    expect(uploadFile.mock.calls[0]?.[0]).toMatchObject({ ownerRef: 'T-9', purpose: 'attachment' });
  });
});

describe('New task dialog (create then link)', { timeout: 15_000 }, () => {
  it('keeps the created task when the link fails, offers a retry, and never creates twice', async () => {
    const retry = vi.fn(() => Promise.resolve());
    const onCreated = vi.fn(() =>
      Promise.reject(new LinkFailed('T-9', retry, new Error('The relation is not allowed.'))),
    );
    const onClose = vi.fn();
    const user = userEvent.setup();
    renderDialog({ onCreated }, onClose);
    await user.type(await screen.findByRole('textbox', { name: 'Title' }), 'Parent for it');
    await user.click(
      within(screen.getByRole('dialog', { name: 'New task' })).getByRole('button', {
        name: 'Create task',
      }),
    );
    await waitFor(() => {
      expect(notifyMock).toHaveBeenCalledTimes(1);
    });
    expect(createTask).toHaveBeenCalledTimes(1);
    expect(onCreated).toHaveBeenCalledTimes(1);
    expect(onClose).toHaveBeenCalled();
    const toast = notifyMock.mock.calls[0]?.[0] as {
      title: string;
      action?: { label: string; onClick: () => void };
    };
    expect(toast.title).toBe('Created T-9, but could not link it: The relation is not allowed.');
    expect(toast.action?.label).toBe('Retry link');
    toast.action?.onClick();
    await waitFor(() => {
      expect(retry).toHaveBeenCalledTimes(1);
    });
    expect(createTask).toHaveBeenCalledTimes(1);
  });

  it('does not call onCreated or toast when the plain create succeeds', async () => {
    const onCreated = vi.fn(() => Promise.resolve());
    const user = userEvent.setup();
    renderDialog({ onCreated });
    await user.type(await screen.findByRole('textbox', { name: 'Title' }), 'Plain');
    await user.click(
      within(screen.getByRole('dialog', { name: 'New task' })).getByRole('button', {
        name: 'Create task',
      }),
    );
    await waitFor(() => {
      expect(onCreated).toHaveBeenCalledTimes(1);
    });
    expect(notifyMock).not.toHaveBeenCalled();
  });
});
