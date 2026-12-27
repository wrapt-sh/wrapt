import { act, render, renderHook, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { AttachmentChips } from './AttachmentChips';
import { MessageAttachments } from './MessageAttachments';
import { createThreadWithFiles } from './start-with-files';
import { attachDisabledReason, MAX_ATTACHMENTS, useAttachments } from './use-attachments';
import { MAX_ATTACHMENT_BYTES, uploadThreadFile } from './upload';

const uploadFile = vi.fn();
vi.mock('@wrapt/api-client/files', () => ({
  uploadFile: (options: unknown) => uploadFile(options) as unknown,
}));

const file = (name: string, size = 5) =>
  new File([new Uint8Array(size)], name, { type: 'text/plain' });
const meta = (n: number) => ({ id: `file-${String(n)}` });

describe('uploadThreadFile', () => {
  beforeEach(() => {
    uploadFile.mockReset();
  });

  it('registers as an attachment owned by the thread key', async () => {
    uploadFile.mockResolvedValue(meta(1));
    const result = await uploadThreadFile('TH-4', file('a.txt'));
    expect(uploadFile).toHaveBeenCalledWith(
      expect.objectContaining({ ownerRef: 'TH-4', purpose: 'attachment' }),
    );
    expect(result).toEqual({ fileId: 'file-1', name: 'a.txt', size: 5, contentType: 'text/plain' });
  });

  it('defaults the content type', async () => {
    uploadFile.mockResolvedValue(meta(1));
    const result = await uploadThreadFile('TH-4', new File(['x'], 'b.bin'));
    expect(result.contentType).toBe('application/octet-stream');
  });

  it('refuses a file over 25 MB before any request', async () => {
    const big = new File([], 'big.bin');
    Object.defineProperty(big, 'size', { value: MAX_ATTACHMENT_BYTES + 1 });
    await expect(uploadThreadFile('TH-4', big)).rejects.toThrow(
      '“big.bin” is over 25 MB. Choose a smaller file.',
    );
    expect(uploadFile).not.toHaveBeenCalled();
  });
});

describe('useAttachments', () => {
  beforeEach(() => {
    uploadFile.mockReset();
    let n = 0;
    uploadFile.mockImplementation(() => Promise.resolve(meta((n += 1))));
  });

  it('uploads at once with a thread key and exposes the ready ids in order', async () => {
    const { result } = renderHook(() => useAttachments('TH-4'));
    act(() => {
      result.current.add([file('a.txt'), file('b.txt')]);
    });
    expect(result.current.blocked).toBe(true);
    await waitFor(() => {
      expect(result.current.blocked).toBe(false);
    });
    expect(result.current.fileIds).toEqual(['file-1', 'file-2']);
  });

  it('holds files without a key until uploadAll', async () => {
    const { result } = renderHook(() => useAttachments());
    act(() => {
      result.current.add([file('a.txt')]);
    });
    expect(uploadFile).not.toHaveBeenCalled();
    expect(result.current.blocked).toBe(false);
    let outcome;
    await act(async () => {
      outcome = await result.current.uploadAll('TH-9');
    });
    expect(uploadFile).toHaveBeenCalledWith(expect.objectContaining({ ownerRef: 'TH-9' }));
    expect(outcome).toEqual({ fileIds: ['file-1'], failures: [] });
  });

  it('shows a failed upload on its chip and blocks send until it is removed', async () => {
    uploadFile.mockReset();
    uploadFile.mockRejectedValue(new Error('Files can be at most 25 MB.'));
    const { result } = renderHook(() => useAttachments('TH-4'));
    act(() => {
      result.current.add([file('a.txt')]);
    });
    await waitFor(() => {
      expect(result.current.items[0]?.status).toBe('failed');
    });
    expect(result.current.items[0]?.error).toBe('Files can be at most 25 MB.');
    expect(result.current.blocked).toBe(true);
    act(() => {
      result.current.remove(result.current.items[0]?.id ?? '');
    });
    expect(result.current.blocked).toBe(false);
  });

  it('fails a held file over 25 MB at once, never uploads it, and blocks send', async () => {
    uploadFile.mockReset();
    uploadFile.mockResolvedValue(meta(3));
    const { result } = renderHook(() => useAttachments());
    act(() => {
      result.current.add([file('big.bin', MAX_ATTACHMENT_BYTES + 1), file('a.txt')]);
    });
    expect(result.current.items[0]?.status).toBe('failed');
    expect(result.current.items[0]?.error).toBe('“big.bin” is over 25 MB. Choose a smaller file.');
    expect(result.current.blocked).toBe(true);
    let outcome: Awaited<ReturnType<typeof result.current.uploadAll>> | undefined;
    await act(async () => {
      outcome = await result.current.uploadAll('TH-9');
    });
    expect(uploadFile).toHaveBeenCalledTimes(1);
    expect(outcome?.fileIds).toEqual(['file-3']);
    expect(outcome?.failures.map((f) => f.name)).toEqual(['big.bin']);
  });

  it('retries a held file against the thread uploadAll created', async () => {
    uploadFile.mockReset();
    uploadFile.mockRejectedValueOnce(new Error('boom')).mockResolvedValue(meta(8));
    const { result } = renderHook(() => useAttachments());
    act(() => {
      result.current.add([file('a.txt')]);
    });
    await act(async () => {
      await result.current.uploadAll('TH-9');
    });
    expect(result.current.items[0]?.status).toBe('failed');
    act(() => {
      result.current.retry(result.current.items[0]?.id ?? '');
    });
    await waitFor(() => {
      expect(result.current.fileIds).toEqual(['file-8']);
    });
    expect(uploadFile).toHaveBeenLastCalledWith(expect.objectContaining({ ownerRef: 'TH-9' }));
  });

  it('retries a failed upload', async () => {
    uploadFile.mockReset();
    uploadFile.mockRejectedValueOnce(new Error('boom')).mockResolvedValue(meta(7));
    const { result } = renderHook(() => useAttachments('TH-4'));
    act(() => {
      result.current.add([file('a.txt')]);
    });
    await waitFor(() => {
      expect(result.current.items[0]?.status).toBe('failed');
    });
    act(() => {
      result.current.retry(result.current.items[0]?.id ?? '');
    });
    await waitFor(() => {
      expect(result.current.fileIds).toEqual(['file-7']);
    });
  });

  it('aborts an upload in flight when the chip is removed', () => {
    let signal: AbortSignal | undefined;
    uploadFile.mockReset();
    uploadFile.mockImplementation((o: { signal: AbortSignal }) => {
      signal = o.signal;
      return new Promise(() => undefined);
    });
    const { result } = renderHook(() => useAttachments('TH-4'));
    act(() => {
      result.current.add([file('a.txt')]);
    });
    act(() => {
      result.current.remove(result.current.items[0]?.id ?? '');
    });
    expect(signal?.aborted).toBe(true);
    expect(result.current.items).toEqual([]);
  });

  it('refuses files past ten with a message', () => {
    const { result } = renderHook(() => useAttachments());
    act(() => {
      result.current.add(
        Array.from({ length: MAX_ATTACHMENTS + 2 }, (_, i) => file(`f${String(i)}`)),
      );
    });
    expect(result.current.items).toHaveLength(MAX_ATTACHMENTS);
    expect(result.current.message).toMatch(/at most 10 files/);
  });
});

describe('attachDisabledReason', () => {
  it('disables only when capabilities are present and lack attachments_v1', () => {
    expect(attachDisabledReason(undefined)).toBeUndefined();
    expect(attachDisabledReason({})).toBeUndefined();
    expect(attachDisabledReason({ capabilities: ['attachments_v1'] })).toBeUndefined();
    expect(attachDisabledReason({ capabilities: ['x'] })).toBe(
      'Restart the thread on a newer machine image to use this',
    );
  });
});

describe('AttachmentChips', () => {
  it('renders nothing for an empty list', () => {
    const { container } = render(<AttachmentChips items={[]} onRemove={vi.fn()} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('shows name and size and removes a chip', async () => {
    const onRemove = vi.fn();
    render(
      <AttachmentChips
        items={[{ id: 'a', name: 'report.pdf', size: 12 * 1024, status: 'ready', fileId: 'f' }]}
        onRemove={onRemove}
      />,
    );
    expect(screen.getByText('report.pdf')).toBeInTheDocument();
    expect(screen.getByText('12 KB')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Remove report.pdf' }));
    expect(onRemove).toHaveBeenCalledWith('a');
  });

  it('describes a failed chip with its error and offers retry', async () => {
    const onRetry = vi.fn();
    render(
      <AttachmentChips
        items={[{ id: 'a', name: 'x.zip', size: 3.4 * 1024 ** 2, status: 'failed', error: 'Nope' }]}
        onRemove={vi.fn()}
        onRetry={onRetry}
      />,
    );
    expect(screen.getByText('3.4 MB')).toBeInTheDocument();
    expect(screen.getByRole('listitem')).toHaveAccessibleDescription('Nope');
    await userEvent.click(screen.getByRole('button', { name: 'Retry x.zip' }));
    expect(onRetry).toHaveBeenCalledWith('a');
  });

  it('shows a spinner while uploading', () => {
    render(
      <AttachmentChips
        items={[{ id: 'a', name: 'x.zip', size: 1, status: 'uploading' }]}
        onRemove={vi.fn()}
      />,
    );
    expect(screen.getByRole('status')).toHaveTextContent('Uploading x.zip');
  });
});

describe('MessageAttachments', () => {
  it('links a file to its content and leaves a reference as text', () => {
    render(
      <MessageAttachments attachments={[{ name: 'a.pdf', file_id: 'abc' }, { name: 'T-205' }]} />,
    );
    const link = screen.getByRole('link', { name: 'a.pdf' });
    expect(link).toHaveAttribute('href', '/api/v1/files/abc/content');
    expect(link).toHaveAttribute('target', '_blank');
    expect(link).toHaveAttribute('rel', 'noopener');
    expect(screen.getByText('T-205').closest('a')).toBeNull();
  });
});

describe('createThreadWithFiles', () => {
  const calls: { path: string; body: unknown }[] = [];
  let released = 409;
  const server = setupServer(
    http.post('/api/v1/threads', async ({ request }) => {
      calls.push({ path: 'create', body: await request.json() });
      return HttpResponse.json({ key: 'TH-31' }, { status: 201 });
    }),
    http.post('/api/v1/threads/:key/first-input', async ({ request, params }) => {
      calls.push({ path: `release ${String(params.key)}`, body: await request.json() });
      if (released === 409)
        return HttpResponse.json(
          { type: 'x', title: 'Conflict', status: 409, code: 'conflict' },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
        );
      return HttpResponse.json({ seq: 1, queued: false });
    }),
  );
  beforeAll(() => {
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterEach(() => {
    server.resetHandlers();
  });
  afterAll(() => {
    server.close();
  });
  beforeEach(() => {
    calls.length = 0;
    released = 200;
  });

  it('creates held, uploads against the new key, then releases with the ids', async () => {
    const uploadAll = vi.fn((key: string) => {
      calls.push({ path: `upload ${key}`, body: undefined });
      return Promise.resolve({ fileIds: ['f1', 'f2'], failures: [] });
    });
    const result = await createThreadWithFiles({
      body: { message: 'Hello', agent: 'claude' },
      attachments: { uploadAll },
    });
    expect(calls.map((c) => c.path)).toEqual(['create', 'upload TH-31', 'release TH-31']);
    expect(calls[0]?.body).toMatchObject({ hold_first_input: true, message: 'Hello' });
    expect(calls[2]?.body).toEqual({ attachments: ['f1', 'f2'] });
    expect(result.released).toBe(true);
  });

  it('does not release when an upload failed', async () => {
    const failure = { id: 'a', name: 'a.txt', error: 'boom' };
    const result = await createThreadWithFiles({
      body: { message: 'Hello' },
      attachments: { uploadAll: () => Promise.resolve({ fileIds: ['f1'], failures: [failure] }) },
    });
    expect(calls.map((c) => c.path)).toEqual(['create']);
    expect(result).toMatchObject({ released: false, failures: [failure], fileIds: ['f1'] });
    expect(result.thread.key).toBe('TH-31');
  });

  it('counts a 409 on release as already released', async () => {
    released = 409;
    const result = await createThreadWithFiles({
      body: { message: 'Hello' },
      attachments: { uploadAll: () => Promise.resolve({ fileIds: [], failures: [] }) },
    });
    expect(result.released).toBe(true);
  });

  it('reports the created thread before the uploads, and returns it held when the release fails (review)', async () => {
    server.use(
      http.post('/api/v1/threads/:key/first-input', () =>
        HttpResponse.json(
          { type: 'x', title: 'Unavailable', status: 503, code: 'unavailable' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const created: string[] = [];
    const result = await createThreadWithFiles({
      body: { message: 'Hello' },
      attachments: {
        uploadAll: (key) => {
          calls.push({ path: `upload ${key}`, body: undefined });
          return Promise.resolve({ fileIds: ['f1'], failures: [] });
        },
      },
      onCreated: (thread) => {
        created.push(thread.key);
        calls.push({ path: `created ${thread.key}`, body: undefined });
      },
    });
    expect(calls.map((c) => c.path)).toEqual(['create', 'created TH-31', 'upload TH-31']);
    expect(created).toEqual(['TH-31']);
    expect(result).toMatchObject({ released: false, failures: [], fileIds: ['f1'] });
    expect(result.thread.key).toBe('TH-31');
    expect(result.releaseError).toBeDefined();
  });
});

describe('discard', () => {
  it('drops only the files a sent message carried (review)', async () => {
    let n = 0;
    uploadFile.mockImplementation(() => Promise.resolve({ id: `file-${String((n += 1))}` }));
    const { result } = renderHook(() => useAttachments('TH-1'));
    act(() => {
      result.current.add([new File(['a'], 'a.txt')]);
    });
    await waitFor(() => {
      expect(result.current.fileIds).toEqual(['file-1']);
    });
    act(() => {
      result.current.add([new File(['b'], 'b.txt')]);
    });
    await waitFor(() => {
      expect(result.current.fileIds).toEqual(['file-1', 'file-2']);
    });
    act(() => {
      result.current.discard(['file-1']);
    });
    expect(result.current.items.map((i) => i.name)).toEqual(['b.txt']);
  });
});
