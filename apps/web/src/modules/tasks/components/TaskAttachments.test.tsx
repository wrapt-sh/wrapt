import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { UploadError, type UploadFileOptions } from '@wrapt/api-client/files';
import type { TaskAttachment } from '../types';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { TaskAttachments } from './TaskAttachments';
import { storyViewer } from './story-data';

const api = vi.hoisted(() => ({
  invalidateTasks: vi.fn(),
  removeTaskFile: vi.fn(),
  taskFilesRequest: vi.fn(),
}));
vi.mock('../api', () => api);
const files: TaskAttachment[] = [
  {
    id: 'image-1',
    filename: 'flow.png',
    content_type: 'image/png',
    size_bytes: 2048,
    created_at: '2026-10-24T12:00:00Z',
    created_by: 'tom',
    created_by_name: null,
    agent_ref: null,
    content_url: '/api/v1/files/image-1/content',
  },
  {
    id: 'doc-1',
    filename: 'brief.txt',
    content_type: 'text/plain',
    size_bytes: 500,
    created_at: '2026-10-24T12:00:00Z',
    created_by: storyViewer.id,
    created_by_name: 'Viewer name from identity',
    agent_ref: null,
    content_url: '/api/v1/files/doc-1/content',
  },
];
beforeEach(() => {
  vi.clearAllMocks();
  api.removeTaskFile.mockResolvedValue(undefined);
});
const props = {
  taskKey: 'T-1',
  attachments: files,
  viewer: storyViewer,
  people: [{ id: 'tom', name: 'Tom Vale' }],
};

describe('task attachments (WK1c D14)', () => {
  it('prefers the server uploader name over people and hides unknown ids (M4)', () => {
    const attachment = files[0];
    if (!attachment) throw new Error('Missing attachment fixture');
    render(
      <TaskAttachments
        {...props}
        attachments={[
          { ...attachment, created_by_name: 'Tom from identity' },
          {
            ...attachment,
            id: 'unknown',
            created_by: 'unknown-uploader-id',
            created_by_name: null,
          },
        ]}
      />,
    );
    expect(screen.getByText('Tom from identity')).toBeVisible();
    expect(screen.queryByText('Tom Vale')).not.toBeInTheDocument();
    expect(screen.getByText('Unknown person')).toBeVisible();
    expect(screen.queryByText('unknown-uploader-id')).not.toBeInTheDocument();
  });
  it('lists names, sizes and people, previews images and links to content', () => {
    render(<TaskAttachments {...props} />);
    expect(screen.getByRole('heading', { name: 'Attachments' })).toBeInTheDocument();
    expect(screen.getByRole('img', { name: 'flow.png' })).toHaveAttribute(
      'src',
      '/api/v1/files/image-1/content',
    );
    expect(screen.getByText('2 KB')).toBeInTheDocument();
    expect(screen.getByText('Tom Vale')).toBeInTheDocument();
    expect(screen.getByText('Me')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Download brief.txt' })).toHaveAttribute(
      'href',
      files[1]?.content_url,
    );
  });
  it('renders nothing when files are unavailable', () => {
    const { container } = render(<TaskAttachments {...props} attachments={null} />);
    expect(container).toBeEmptyDOMElement();
  });
  it('refuses a file over 100 MB before calling the helper', async () => {
    const upload = vi.fn();
    render(<TaskAttachments {...props} upload={upload} />);
    const file = new File(['x'], 'large.txt', { type: 'text/plain' });
    Object.defineProperty(file, 'size', { value: 100 * 1024 ** 2 + 1 });
    await userEvent.setup().upload(screen.getByLabelText('Attach files'), file);
    expect(screen.getByRole('alert')).toHaveTextContent('100 MB');
    expect(upload).not.toHaveBeenCalled();
    expect(api.taskFilesRequest).not.toHaveBeenCalled();
  });
  it.each(['picker', 'drop'])(
    '%s uploads for the owner, reports progress, supports Cancel',
    async (source) => {
      let options: UploadFileOptions | undefined;
      const upload = vi.fn((input: UploadFileOptions) => {
        options = input;
        return new Promise<never>((_resolve, reject) => {
          input.signal?.addEventListener('abort', () => {
            reject(new UploadError('aborted'));
          });
        });
      });
      render(<TaskAttachments {...props} attachments={[]} upload={upload} />);
      const file = new File(['hello'], 'brief.txt', { type: 'text/plain' });
      if (source === 'picker')
        await userEvent.setup().upload(screen.getByLabelText('Attach files'), file);
      else
        fireEvent.drop(screen.getByLabelText('Attachments drop zone'), {
          dataTransfer: { files: [file] },
        });
      expect(upload).toHaveBeenCalledWith(
        expect.objectContaining({
          file,
          ownerRef: 'T-1',
          purpose: 'attachment',
          request: api.taskFilesRequest,
        }),
      );
      act(() => {
        options?.onProgress?.({ loaded: 3, total: 5 });
      });
      expect(screen.getByRole('progressbar', { name: 'Uploading brief.txt' })).toHaveAttribute(
        'value',
        '60',
      );
      await userEvent
        .setup()
        .click(screen.getByRole('button', { name: 'Cancel upload of brief.txt' }));
      expect(options?.signal?.aborted).toBe(true);
      await waitFor(() => {
        expect(screen.getByText('Upload canceled.')).toBeInTheDocument();
      });
    },
  );
  it.each(['too_large', 'forbidden', 'quarantined', 'expired', 'network', 'server'] as const)(
    'explains %s and Retry refetches the task on success',
    async (kind) => {
      const upload = vi
        .fn()
        .mockRejectedValueOnce(new UploadError(kind))
        .mockResolvedValueOnce(files[0]);
      render(<TaskAttachments {...props} attachments={[]} upload={upload} />);
      const user = userEvent.setup();
      await user.upload(screen.getByLabelText('Attach files'), new File(['hello'], 'brief.txt'));
      expect(await screen.findByRole('alert')).toHaveTextContent(new UploadError(kind).message);
      await user.click(screen.getByRole('button', { name: 'Retry upload of brief.txt' }));
      await waitFor(() => {
        expect(api.invalidateTasks).toHaveBeenCalledWith(['T-1']);
      });
      expect(upload).toHaveBeenCalledTimes(2);
    },
  );
  it('confirms removal, keeps the file on cancel, and refreshes after deletion', async () => {
    render(<TaskAttachments {...props} />);
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Remove brief.txt' }));
    expect(screen.getByRole('dialog', { name: 'Remove brief.txt?' })).toBeInTheDocument();
    expect(api.removeTaskFile).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button', { name: 'Keep file' }));
    expect(api.removeTaskFile).not.toHaveBeenCalled();
    await user.click(screen.getByRole('button', { name: 'Remove brief.txt' }));
    await user.click(screen.getByRole('button', { name: 'Remove file' }));
    await waitFor(() => {
      expect(api.removeTaskFile).toHaveBeenCalledWith('T-1', 'doc-1');
    });
  });
});
