import { beforeEach, describe, expect, expectTypeOf, it, vi } from 'vitest';
import type { Paths } from '../client/index.ts';
import type { FetchResultLike } from '../query/index.ts';
import {
  UploadError,
  uploadFile,
  type FileMeta,
  type UploadFileOptions,
  type UploadProgress,
  type UploadRequest,
} from './index.ts';
import { failure, FakeStore, FilesServer, multipartFile, result } from './testing.ts';

let server: FilesServer;
let store: FakeStore;
const brief = new File(['hello'], 'brief.txt', { type: 'text/plain' });
function start(options: Partial<UploadFileOptions> = {}) {
  return uploadFile({
    file: brief,
    ownerRef: 'T-1',
    purpose: 'attachment',
    request: server.request,
    createXHR: store.createXHR,
    ...options,
  });
}
function multipart() {
  server.mode = 'multipart';
  server.size = multipartFile.size;
  return multipartFile;
}
const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

beforeEach(() => {
  server = new FilesServer();
  store = new FakeStore(server);
});

describe('uploadFile (E1, D20)', { timeout: 15_000 }, () => {
  it('accepts the SDK request shape and returns generated file metadata', () => {
    type SdkRequest = <T>(
      method: 'GET' | 'POST' | 'PUT' | 'PATCH' | 'DELETE',
      path: keyof Paths,
      options?: {
        body?: unknown;
        signal?: AbortSignal | undefined;
        idempotencyKey?: string | undefined;
        pathParams?: Record<string, string> | undefined;
      },
    ) => Promise<FetchResultLike<T>>;
    expectTypeOf<SdkRequest>().toExtend<UploadRequest>();
    expectTypeOf<ReturnType<typeof uploadFile>>().toEqualTypeOf<Promise<FileMeta>>();
  });

  it('registers a single upload with SHA-256, reports bytes and completes without a part manifest', async () => {
    const progress: UploadProgress[] = [];
    store.onSend = (xhr) => {
      xhr.progress(2);
      xhr.respond();
    };
    expect(await start({ onProgress: (value) => progress.push(value) })).toMatchObject({
      id: server.id,
      status: 'ready',
    });
    expect(server.calls[0]).toMatchObject({
      method: 'POST',
      path: '/api/v1/files/uploads',
      options: {
        body: {
          owner_ref: 'T-1',
          purpose: 'attachment',
          filename: 'brief.txt',
          content_type: 'text/plain',
          size: 5,
          sha256: '2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824',
        },
      },
    });
    expect(store.sent).toHaveLength(1);
    expect(store.sent[0]?.method).toBe('PUT');
    expect(await store.sent[0]?.body?.text()).toBe('hello');
    expect(store.sent[0]?.headers.get('Content-Type')).toBe('text/plain');
    expect(progress).toContainEqual({ loaded: 2, total: 5 });
    expect(progress.at(-1)).toEqual({ loaded: 5, total: 5 });
    expect(server.callsTo(':complete')[0]?.options).toMatchObject({
      pathParams: { id: server.id },
      body: {},
    });
    for (const call of server.calls.filter((call) => call.method === 'POST'))
      expect(call.options.idempotencyKey).toMatch(/^[0-9A-HJKMNP-TV-Z]{26}$/);
    expect(new Set(server.calls.map((call) => call.options.idempotencyKey)).size).toBe(2);
  });

  it('uploads an empty file and uses the fallback MIME type', async () => {
    server.size = 0;
    await start({ file: new File([], 'empty.bin') });
    expect(server.calls[0]?.options.body).toMatchObject({
      size: 0,
      content_type: 'application/octet-stream',
      sha256: 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855',
    });
    expect(store.sent[0]?.body?.size).toBe(0);
    expect(server.callsTo(':complete')).toHaveLength(1);
  });

  it('uses the native XMLHttpRequest by default', async () => {
    const Native = vi.fn(function () {
      return store.createXHR();
    });
    vi.stubGlobal('XMLHttpRequest', Native);
    try {
      await start({ createXHR: undefined });
      expect(Native).toHaveBeenCalledOnce();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('slices multipart bytes at part_size, allows at most four in flight and completes with sorted ETags', async () => {
    const file = multipart();
    store.auto = false;
    const done = start({ file });
    await vi.waitFor(() => {
      expect(store.sent).toHaveLength(4);
    });
    expect(server.calls[0]?.options.body).not.toHaveProperty('sha256');
    store.sent[2]?.respond();
    await vi.waitFor(() => {
      expect(store.sent).toHaveLength(5);
    });
    await vi.waitFor(async () => {
      for (const xhr of store.active.toReversed()) xhr.respond();
      await flush();
      expect(server.callsTo(':complete')).toHaveLength(1);
    });
    await done;
    expect(store.maxActive).toBe(4);
    expect(store.sent.map((xhr) => xhr.body?.size)).toEqual([
      server.partSize,
      server.partSize,
      server.partSize,
      server.partSize,
      server.partSize,
      server.partSize,
      4 * 1024 ** 2 + 7,
    ]);
    expect(await store.sent.at(-1)?.body?.slice(-7).text()).toBe('1234567');
    expect(server.callsTo(':complete')[0]?.options.body).toEqual({
      parts: Array.from({ length: 7 }, (_, i) => ({ n: i + 1, etag: `"part-${String(i + 1)}"` })),
    });
  });

  it('aggregates concurrent part progress without exceeding the file size', async () => {
    const file = multipart();
    const progress: UploadProgress[] = [];
    store.onSend = (xhr) => {
      xhr.progress(Math.min(4, xhr.body?.size ?? 0));
      xhr.progress((xhr.body?.size ?? 0) + 100);
      xhr.respond();
    };
    await start({ file, onProgress: (value) => progress.push(value) });
    expect(progress.at(-1)).toEqual({ loaded: file.size, total: file.size });
    expect(
      progress.every(
        (value) => value.loaded >= 0 && value.loaded <= file.size && value.total === file.size,
      ),
    ).toBe(true);
    expect(
      progress.some((value) => value.loaded > server.partSize && value.loaded < file.size),
    ).toBe(true);
  });

  it.each(['single', 'multipart'] as const)(
    'refreshes an expired %s part URL once',
    async (mode) => {
      const file = mode === 'multipart' ? multipart() : brief;
      store.onSend = (xhr) => {
        if (xhr.part === 1 && !xhr.url.includes('fresh=1')) xhr.respond(403);
        else xhr.respond();
      };
      await start({ file });
      expect(server.callsTo(':refresh')).toHaveLength(1);
      expect(server.callsTo(':refresh')[0]?.options).toMatchObject({
        body: { parts: [1] },
        pathParams: { id: server.id },
      });
      expect(store.sent.filter((xhr) => xhr.part === 1)).toHaveLength(2);
    },
  );

  it('does not refresh a repeatedly expired part more than once', async () => {
    store.onSend = (xhr) => {
      xhr.respond(403);
    };
    await expect(start()).rejects.toMatchObject({ kind: 'expired', uploadId: server.id });
    expect(store.sent).toHaveLength(2);
    expect(server.callsTo(':refresh')).toHaveLength(1);
    expect(server.callsTo(':complete')).toHaveLength(0);
  });

  it('resumes after a network failure, cancels peers and skips parts already in the store', async () => {
    const file = multipart();
    let failed = false;
    store.onSend = (xhr) => {
      if (xhr.part === 2 && !failed) {
        failed = true;
        xhr.fail();
      } else xhr.respond();
    };
    await start({ file });
    expect(server.callsTo('/uploads/{id}')).toHaveLength(1);
    expect(store.sent.filter((xhr) => xhr.part === 1)).toHaveLength(1);
    expect(store.sent.filter((xhr) => xhr.part === 2)).toHaveLength(2);
    expect(store.sent.some((xhr) => xhr.aborted)).toBe(true);
    expect(server.parts.size).toBe(7);
    expect(store.maxActive).toBeLessThanOrEqual(4);
  });

  it('recovers a lost PUT response using the store ETag without sending those bytes twice', async () => {
    store.onSend = (xhr) => {
      server.parts.set(1, { n: 1, etag: '"stored"', size: 5 });
      xhr.fail();
    };
    await start();
    expect(store.sent).toHaveLength(1);
    expect(server.callsTo('/uploads/{id}')).toHaveLength(1);
    expect(server.callsTo(':complete')).toHaveLength(1);
  });

  it('limits automatic network recovery and exposes the upload id for later resume', async () => {
    store.onSend = (xhr) => {
      xhr.fail();
    };
    await expect(start()).rejects.toMatchObject({ kind: 'network', uploadId: server.id });
    expect(server.callsTo('/uploads/{id}')).toHaveLength(1);
    expect(store.sent).toHaveLength(2);
  });

  it('resumes an existing upload with fresh URLs and the server ETags', async () => {
    const file = multipart();
    server.parts.set(1, { n: 1, etag: '"already-stored"', size: server.partSize });
    const progress: UploadProgress[] = [];
    await start({ file, uploadId: server.id, onProgress: (value) => progress.push(value) });
    expect(server.callsTo('/files/uploads')).toHaveLength(0);
    expect(server.calls[0]?.path).toBe('/api/v1/files/uploads/{id}');
    expect(store.sent.map((xhr) => xhr.part)).toEqual([2, 3, 4, 5, 6, 7]);
    expect(server.callsTo(':refresh')[0]?.options.body).toEqual({ parts: [2, 3, 4, 5, 6, 7] });
    expect(server.callsTo(':complete')[0]?.options.body).toMatchObject({
      parts: [
        { n: 1, etag: '"already-stored"' },
        ...Array.from({ length: 6 }, (_, i) => ({ n: i + 2, etag: `"part-${String(i + 2)}"` })),
      ],
    });
    expect(progress).toContainEqual({ loaded: server.partSize, total: file.size });
  });

  it('reuploads an incorrectly sized stored part instead of trusting it', async () => {
    server.parts.set(1, { n: 1, etag: '"short"', size: 2 });
    await start({ uploadId: server.id });
    expect(store.sent).toHaveLength(1);
  });

  it('aborts all in-flight parts, queues no more work and ignores late progress', async () => {
    const file = multipart();
    const controller = new AbortController();
    const progress = vi.fn();
    store.auto = false;
    const done = start({ file, signal: controller.signal, onProgress: progress });
    const rejected = expect(done).rejects.toMatchObject({ kind: 'aborted', uploadId: server.id });
    await vi.waitFor(() => {
      expect(store.sent).toHaveLength(4);
    });
    controller.abort();
    await rejected;
    const reported = progress.mock.calls.length;
    for (const xhr of store.sent) {
      expect(xhr.aborted).toBe(true);
      xhr.progress(1);
      xhr.respond();
    }
    await flush();
    expect(progress).toHaveBeenCalledTimes(reported);
    expect(store.sent).toHaveLength(4);
    expect(server.calls).toHaveLength(1);
  });

  it('does no work for an already aborted signal', async () => {
    await expect(start({ signal: AbortSignal.abort() })).rejects.toMatchObject({ kind: 'aborted' });
    expect(server.calls).toHaveLength(0);
    expect(store.sent).toHaveLength(0);
  });

  it('sends no parts if canceled while registration is pending', async () => {
    const controller = new AbortController();
    server.override = (call) => {
      if (call.path === '/api/v1/files/uploads') controller.abort();
      return undefined;
    };
    await expect(start({ signal: controller.signal })).rejects.toMatchObject({ kind: 'aborted' });
    expect(server.calls[0]?.options.signal?.aborted).toBe(true);
    expect(store.sent).toHaveLength(0);
    expect(server.callsTo(':complete')).toHaveLength(0);
  });

  it('does not complete when canceled by the final progress notification', async () => {
    const controller = new AbortController();
    await expect(
      start({
        signal: controller.signal,
        onProgress: ({ loaded, total }) => {
          if (loaded === total) controller.abort();
        },
      }),
    ).rejects.toMatchObject({ kind: 'aborted' });
    expect(server.callsTo(':complete')).toHaveLength(0);
  });

  it.each([
    [413, 'too_large'],
    [422, 'quarantined'],
    [403, 'forbidden'],
    [503, 'server'],
  ] as const)('maps API status %i to typed %s errors', async (status, kind) => {
    server.override = () => failure(status);
    const error = await start().catch((error: unknown) => error);
    expect(error).toBeInstanceOf(UploadError);
    expect(error).toMatchObject({ kind, status });
    expect(store.sent).toHaveLength(0);
  });

  it.each(['error', 'timeout'])('handles XHR %s as a network failure', async (event) => {
    store.onSend = (xhr) => {
      xhr.fail(event);
    };
    await expect(start()).rejects.toMatchObject({ kind: 'network' });
    expect(server.callsTo(':complete')).toHaveLength(0);
  });

  it('refuses to complete multipart when CORS does not expose ETag', async () => {
    const file = multipart();
    store.onSend = (xhr) => {
      xhr.respond(200, null);
    };
    await expect(start({ file })).rejects.toMatchObject({ kind: 'server' });
    expect(server.callsTo(':complete')).toHaveLength(0);
    expect(store.active).toHaveLength(0);
  });

  it('recovers an already published completion replay (409, ready)', async () => {
    server.override = (call) => (call.path.endsWith(':complete') ? failure(409) : undefined);
    expect(await start()).toMatchObject({ id: server.id, status: 'ready' });
    expect(server.calls.map((call) => call.path)).toEqual([
      '/api/v1/files/uploads',
      '/api/v1/files/uploads/{id}:complete',
      '/api/v1/files/{id}',
    ]);
    expect(server.callsTo(':complete')).toHaveLength(1);
  });

  it('recovers a superseded completion, reuploads missing parts and uses a new idempotency key', async () => {
    const file = multipart();
    let superseded = false;
    server.override = (call) => {
      if (call.path.endsWith(':complete') && !superseded) {
        superseded = true;
        server.parts.delete(2);
        return failure(409);
      }
      if (call.path === '/api/v1/files/{id}') return failure(404);
      return undefined;
    };
    await start({ file });
    const completions = server.callsTo(':complete');
    expect(completions).toHaveLength(2);
    expect(completions[0]?.options.idempotencyKey).not.toBe(completions[1]?.options.idempotencyKey);
    expect(store.sent.filter((xhr) => xhr.part === 2)).toHaveLength(2);
    expect(store.sent.filter((xhr) => xhr.part === 1)).toHaveLength(1);
    expect(server.callsTo('/uploads/{id}')).toHaveLength(1);
  });

  it('recovers a lost completion response by reading the ready file', async () => {
    server.override = (call) => {
      if (call.path.endsWith(':complete')) throw new TypeError('Connection lost');
      return undefined;
    };
    expect(await start()).toMatchObject({ status: 'ready' });
    expect(store.sent).toHaveLength(1);
    expect(server.callsTo(':complete')).toHaveLength(1);
  });

  it.each(['timestamp', 'not_found', 'deleted'] as const)(
    'reports expired completion recovery from %s and asks to upload again',
    async (kind) => {
      server.override = (call) => {
        if (call.path.endsWith(':complete')) return failure(409);
        if (call.path === '/api/v1/files/{id}') return failure(404);
        if (call.path === '/api/v1/files/uploads/{id}') {
          if (kind === 'not_found') return failure(404);
          return result({
            ...server.state(),
            ...(kind === 'timestamp'
              ? { expires_at: '2000-01-01T00:00:00Z' }
              : { status: 'deleted' }),
          });
        }
        return undefined;
      };
      await expect(start()).rejects.toMatchObject({
        kind: 'expired',
        message: expect.stringContaining('Upload again') as unknown,
      });
      expect(server.callsTo(':complete')).toHaveLength(1);
      expect(store.sent).toHaveLength(1);
    },
  );

  it('limits completion recovery to three fresh-key retries', async () => {
    server.override = (call) =>
      call.path.endsWith(':complete')
        ? failure(409)
        : call.path === '/api/v1/files/{id}'
          ? failure(404)
          : undefined;
    await expect(start()).rejects.toMatchObject({ kind: 'server', uploadId: server.id });
    const completions = server.callsTo(':complete');
    expect(completions).toHaveLength(4);
    expect(new Set(completions.map((call) => call.options.idempotencyKey)).size).toBe(4);
    expect(store.sent).toHaveLength(1);
  });

  it('preserves access errors during completion recovery', async () => {
    server.override = (call) =>
      call.path.endsWith(':complete')
        ? failure(409)
        : call.path === '/api/v1/files/{id}'
          ? failure(403)
          : undefined;
    await expect(start()).rejects.toMatchObject({ kind: 'forbidden' });
    expect(server.callsTo('/uploads/{id}')).toHaveLength(0);
  });
});
