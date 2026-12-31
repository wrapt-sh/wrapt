import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import type { ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Thread } from '../types';
import { Composer } from './Composer';

const uploadFile = vi.fn();
vi.mock('@wrapt/api-client/files', () => ({
  uploadFile: (options: unknown) => uploadFile(options) as unknown,
}));
const sendMessage = vi.fn();
vi.mock('../requests', () => ({
  sendMessage: (...args: unknown[]) => sendMessage(...args) as unknown,
  interruptThread: vi.fn(),
  resumeThread: vi.fn(),
}));
vi.mock('@/shell/sdk', () => ({
  useCurrentUser: () => ({ id: 'user-1', role: 'member' }),
  useEditorServices: () => ({ searchRefs: () => Promise.resolve([]) }),
  usePluginEnabled: () => false,
  useThings: () => [],
  anyOf: () => 'a thread or loop',
  moduleRequest: vi.fn(),
  useShortcut: () => undefined,
  // The composer parts the SDK shares with Home (plan E2): no reference search, no dictation here.
  useRefPicker: () => ({ list: null, aria: {}, open: false, onKeyDown: () => false }),
  useDictation: () => ({
    supported: false,
    listening: false,
    preparing: false,
    interim: undefined,
    toggle: vi.fn(),
    stop: vi.fn(),
    cancel: vi.fn(),
  }),
  DictationButton: (): ReactNode => null,
  DictationGhost: (): ReactNode => null,
  // The thread options (TC5's Plan first) are not loaded here.
  auxQueryOptions: ({ module, name }: { module: string; name: string }) => ({
    queryKey: [module, 'aux', name],
    queryFn: vi.fn(),
    enabled: false,
  }),
}));
vi.mock('@tanstack/react-router', () => ({ useRouter: () => ({ history: { push: vi.fn() } }) }));
vi.mock('./PermissionChip', () => ({ PermissionChip: (): ReactNode => null }));
vi.mock('./FollowModelChip', () => ({ FollowModelChip: (): ReactNode => null }));
vi.mock('./use-presence', () => ({ usePresence: () => () => undefined }));
vi.mock('../hooks/use-thread-actions', () => ({ reportFailure: vi.fn() }));

const file = (name: string) => new File([new Uint8Array(5)], name, { type: 'text/plain' });

function thread(extra: Record<string, unknown> = {}): Thread {
  return {
    key: 'TH-1',
    title: 'Fix the importer',
    agent: 'claude',
    status: 'idle',
    kind: 'chat',
    owner_id: 'user-1',
    version: 1,
    ...extra,
  } as unknown as Thread;
}

const show = (t: Thread) =>
  render(
    <QueryClientProvider client={new QueryClient()}>
      <Composer thread={t} />
    </QueryClientProvider>,
  );

const chooseFiles = (...files: File[]) => {
  fireEvent.change(screen.getByTestId('attach-input'), { target: { files } });
};
const dropZone = () => screen.getByLabelText('Message Claude Code').parentElement as HTMLElement;

describe('Composer attachments', () => {
  beforeEach(() => {
    uploadFile.mockReset();
    sendMessage.mockReset();
    let n = 0;
    uploadFile.mockImplementation(() => Promise.resolve({ id: `file-${String((n += 1))}` }));
    sendMessage.mockResolvedValue({ seq: 7, queued: false });
  });
  afterEach(cleanup);

  it('adds chosen files as chips through the + menu item', async () => {
    const user = userEvent.setup();
    show(thread());
    await user.click(screen.getByRole('button', { name: 'Add' }));
    expect(await screen.findByRole('menuitem', { name: /Attach files/ })).toBeEnabled();
    chooseFiles(file('brief.txt'));
    expect(screen.getByText('brief.txt')).toBeInTheDocument();
    await waitFor(() => {
      expect(uploadFile).toHaveBeenCalledWith(
        expect.objectContaining({ ownerRef: 'TH-1', purpose: 'attachment' }),
      );
    });
  });

  it('removes a chip', async () => {
    const user = userEvent.setup();
    show(thread());
    chooseFiles(file('brief.txt'));
    await user.click(screen.getByRole('button', { name: 'Remove brief.txt' }));
    expect(screen.queryByText('brief.txt')).toBeNull();
  });

  it('adds dropped files', () => {
    show(thread());
    fireEvent.drop(dropZone(), {
      dataTransfer: { files: [file('dropped.txt')], types: ['Files'] },
    });
    expect(screen.getByText('dropped.txt')).toBeInTheDocument();
  });

  it('blocks send while an upload failed and says why', async () => {
    const user = userEvent.setup();
    uploadFile.mockRejectedValue(new Error('The upload failed.'));
    show(thread());
    chooseFiles(file('brief.txt'));
    await user.type(screen.getByLabelText('Message Claude Code'), 'see the file');
    expect(await screen.findByText(/A file did not upload/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Send' })).toBeDisabled();
    await user.keyboard('{Enter}');
    expect(sendMessage).not.toHaveBeenCalled();
  });

  it('posts the file ids with the message and clears the chips', async () => {
    const user = userEvent.setup();
    show(thread());
    chooseFiles(file('a.txt'), file('b.txt'));
    await user.type(screen.getByLabelText('Message Claude Code'), 'look');
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
    });
    await user.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(sendMessage).toHaveBeenCalledWith(
        'TH-1',
        { text: 'look', attachments: ['file-1', 'file-2'] },
        expect.any(String),
      );
    });
    await waitFor(() => {
      expect(screen.queryByText('a.txt')).toBeNull();
    });
  });

  it('keeps a file added while the message is being sent (review)', async () => {
    const user = userEvent.setup();
    let answer: (value: unknown) => void = () => undefined;
    sendMessage.mockImplementation(
      () =>
        new Promise((resolve) => {
          answer = resolve;
        }),
    );
    show(thread());
    chooseFiles(file('a.txt'));
    await user.type(screen.getByLabelText('Message Claude Code'), 'look');
    await waitFor(() => {
      expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled();
    });
    await user.click(screen.getByRole('button', { name: 'Send' }));
    await waitFor(() => {
      expect(sendMessage).toHaveBeenCalledTimes(1);
    });
    chooseFiles(file('b.txt'));
    await waitFor(() => {
      expect(uploadFile).toHaveBeenCalledTimes(2);
    });
    answer({ seq: 7, queued: false });
    await waitFor(() => {
      expect(screen.queryByText('a.txt')).toBeNull();
    });
    expect(screen.getByText('b.txt')).toBeInTheDocument();
  });

  it('sends no attachments field without files', async () => {
    const user = userEvent.setup();
    show(thread());
    await user.type(screen.getByLabelText('Message Claude Code'), 'hi{Enter}');
    await waitFor(() => {
      expect(sendMessage).toHaveBeenCalledWith('TH-1', { text: 'hi' }, expect.any(String));
    });
  });

  it('disables the item with the outdated-image reason and ignores a drop', async () => {
    const user = userEvent.setup();
    show(thread({ sandbox: { capabilities: ['other_v1'] } }));
    await user.click(screen.getByRole('button', { name: 'Add' }));
    const item = await screen.findByRole('menuitem', { name: /Attach files/ });
    expect(item).toHaveAttribute('aria-disabled', 'true');
    expect(item).toHaveTextContent('Restart the thread on a newer machine image to use this');
    fireEvent.drop(dropZone(), { dataTransfer: { files: [file('x.txt')], types: ['Files'] } });
    expect(screen.queryByText('x.txt')).toBeNull();
    expect(screen.getByRole('alert')).toHaveTextContent('Restart the thread on a newer machine');
  });

  it('offers no Attach files on a loop run', async () => {
    show(thread({ kind: 'loop_run' }));
    await userEvent.click(screen.getByRole('button', { name: 'Add' }));
    expect(await screen.findByRole('menuitem', { name: 'Plugins' })).toBeVisible();
    expect(screen.queryByRole('menuitem', { name: 'Attach files' })).toBeNull();
  });
});
