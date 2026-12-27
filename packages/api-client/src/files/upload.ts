import type { components } from '../generated/schema.ts';
import { ApiError, newIdempotencyKey, unwrap, type FetchResultLike } from '../query/index.ts';
import { toUploadError, UploadError } from './errors.ts';
import { sha256 } from './sha256.ts';

type Schema = components['schemas'];
export type FileMeta = Schema['FileMeta'];
export type UploadRequestPath =
  | '/api/v1/files/uploads'
  | '/api/v1/files/uploads/{id}'
  | '/api/v1/files/uploads/{id}:refresh'
  | '/api/v1/files/uploads/{id}:complete'
  | '/api/v1/files/{id}';

/** The subset of SDK moduleRequest options used by files. */
export interface UploadRequestOptions {
  body?: unknown;
  signal?: AbortSignal | undefined;
  idempotencyKey?: string | undefined;
  pathParams?: Record<string, string> | undefined;
}
export type UploadRequest = <T>(
  method: 'GET' | 'POST',
  path: UploadRequestPath,
  options?: UploadRequestOptions,
) => Promise<FetchResultLike<T>>;

/** Native XMLHttpRequest implements this seam; tests can supply a small fake. */
export interface UploadXHR extends Pick<EventTarget, 'addEventListener' | 'removeEventListener'> {
  readonly upload: Pick<EventTarget, 'addEventListener' | 'removeEventListener'>;
  readonly status: number;
  open(method: string, url: string): void;
  setRequestHeader(name: string, value: string): void;
  getResponseHeader(name: string): string | null;
  send(body: Blob): void;
  abort(): void;
}
export interface UploadProgress {
  loaded: number;
  total: number;
}
export interface UploadFileOptions {
  file: File;
  ownerRef: string;
  purpose: Schema['Purpose'];
  request: UploadRequest;
  onProgress?: ((progress: UploadProgress) => void) | undefined;
  signal?: AbortSignal | undefined;
  createXHR?: (() => UploadXHR) | undefined;
  /** Resume with the original file and the id from UploadError.uploadId. */
  uploadId?: string | undefined;
}

const SINGLE_LIMIT = 100 * 1024 ** 2;
const MAX_COMPLETION_RECOVERIES = 3;

/** Upload bytes directly to storage; all Wrapt API calls use the caller's transport. */
export function uploadFile(options: UploadFileOptions): Promise<FileMeta> {
  return new Upload(options).run();
}

class Upload {
  private readonly controller = new AbortController();
  private id: string | undefined;
  private mode: Schema['UploadMode'] = 'single';
  private partSize = 1;
  private count = 1;
  private expires = '';
  private readonly urls = new Map<number, string>();
  private readonly uploaded = new Map<number, string>();
  private readonly loaded = new Map<number, number>();
  private readonly refreshed = new Set<number>();
  private reported = 0;
  private resumed = false;

  constructor(private readonly options: UploadFileOptions) {
    this.id = options.uploadId;
  }

  async run(): Promise<FileMeta> {
    const cancel = () => {
      this.controller.abort();
    };
    this.options.signal?.addEventListener('abort', cancel, { once: true });
    if (this.options.signal?.aborted) cancel();
    try {
      this.check();
      this.report();
      if (this.id) await this.readState();
      else await this.register();
      await this.transferWithRecovery();
      return await this.complete();
    } catch (error) {
      throw toUploadError(
        this.controller.signal.aborted ? new UploadError('aborted') : error,
        this.id,
      );
    } finally {
      this.options.signal?.removeEventListener('abort', cancel);
      this.controller.abort();
    }
  }

  private check(signal = this.controller.signal): void {
    if (signal.aborted) throw new UploadError('aborted');
  }

  private checkExpiry(): void {
    if (!(Date.parse(this.expires) > Date.now())) throw new UploadError('expired');
  }

  private async api<T>(
    method: 'GET' | 'POST',
    path: UploadRequestPath,
    body?: unknown,
  ): Promise<T> {
    this.check();
    const response = await this.options.request<T>(method, path, {
      signal: this.controller.signal,
      ...(body === undefined ? {} : { body }),
      ...(this.id === undefined ? {} : { pathParams: { id: this.id } }),
      ...(method === 'POST' ? { idempotencyKey: newIdempotencyKey() } : {}),
    });
    this.check();
    return unwrap(response);
  }

  private configure(mode: Schema['UploadMode'], partSize: number, count?: number): void {
    this.mode = mode;
    this.partSize = mode === 'single' ? Math.max(1, this.options.file.size) : partSize;
    if (!Number.isSafeInteger(this.partSize) || this.partSize <= 0) throw new UploadError('server');
    this.count = mode === 'single' ? 1 : Math.ceil(this.options.file.size / this.partSize);
    if (this.count < 1 || (count !== undefined && this.count !== count))
      throw new UploadError('server', {
        message: 'The file does not match the upload part count.',
      });
  }

  private async register(): Promise<void> {
    const { file, ownerRef, purpose } = this.options;
    const digest =
      file.size <= SINGLE_LIMIT ? await sha256(file, this.controller.signal) : undefined;
    const body: Schema['RegisterUploadBody'] = {
      owner_ref: ownerRef,
      purpose,
      filename: file.name,
      content_type: file.type || 'application/octet-stream',
      size: file.size,
      ...(digest === undefined ? {} : { sha256: digest }),
    };
    const ticket = await this.api<Schema['UploadTicket']>('POST', '/api/v1/files/uploads', body);
    this.id = ticket.upload_id;
    this.configure(ticket.mode, ticket.part_size);
    this.expires = ticket.expires_at;
    this.checkExpiry();
    for (const part of ticket.parts) this.urls.set(part.n, part.url);
  }

  private size(n: number): number {
    return Math.min(this.partSize, this.options.file.size - (n - 1) * this.partSize);
  }

  private missing(): number[] {
    return Array.from({ length: this.count }, (_, i) => i + 1).filter((n) => !this.uploaded.has(n));
  }

  private async readState(): Promise<void> {
    const state = await this.api<Schema['UploadState']>('GET', '/api/v1/files/uploads/{id}');
    this.expires = state.expires_at;
    this.checkExpiry();
    if (state.status === 'quarantined') throw new UploadError('quarantined');
    if (state.status !== 'pending') throw new UploadError('expired');
    this.configure(state.mode, state.part_size, state.part_count);
    this.uploaded.clear();
    this.loaded.clear();
    for (const part of state.uploaded_parts) {
      if (
        Number.isInteger(part.n) &&
        part.n >= 1 &&
        part.n <= this.count &&
        part.size === this.size(part.n) &&
        (this.mode === 'single' || part.etag.trim() !== '')
      ) {
        this.uploaded.set(part.n, part.etag);
        this.loaded.set(part.n, part.size);
      }
    }
    this.report();
  }

  private report(): void {
    if (this.controller.signal.aborted) return;
    this.reported = Math.max(
      this.reported,
      Math.min(
        this.options.file.size,
        [...this.loaded.values()].reduce((sum, value) => sum + value, 0),
      ),
    );
    this.options.onProgress?.({ loaded: this.reported, total: this.options.file.size });
  }

  private async refresh(parts: number[]): Promise<void> {
    this.checkExpiry();
    const fresh = await this.api<Schema['UploadUrls']>(
      'POST',
      '/api/v1/files/uploads/{id}:refresh',
      { parts } satisfies Schema['RefreshUploadBody'],
    );
    this.expires = fresh.expires_at;
    this.checkExpiry();
    for (const part of fresh.parts) this.urls.set(part.n, part.url);
  }

  private async transferWithRecovery(): Promise<void> {
    for (;;) {
      try {
        await this.transfer();
        return;
      } catch (error) {
        this.check();
        if (toUploadError(error).kind !== 'network' || this.resumed) throw error;
        this.resumed = true;
        await this.readState();
      }
    }
  }

  private async transfer(): Promise<void> {
    this.check();
    this.checkExpiry();
    const missing = this.missing();
    const unsigned = missing.filter((n) => !this.urls.has(n));
    if (unsigned.length > 0) await this.refresh(unsigned);
    const controller = new AbortController();
    const cancel = () => {
      controller.abort();
    };
    this.controller.signal.addEventListener('abort', cancel, { once: true });
    if (this.controller.signal.aborted) cancel();
    let next = 0;
    let failure: { error: unknown } | undefined;
    const worker = async () => {
      while (!controller.signal.aborted && !failure) {
        const n = missing[next++];
        if (n === undefined) return;
        try {
          await this.part(n, controller.signal);
        } catch (error) {
          failure ??= { error };
          controller.abort();
        }
      }
    };
    try {
      await Promise.all(Array.from({ length: Math.min(4, missing.length) }, worker));
      if (failure) throw failure.error;
      this.check();
    } finally {
      this.controller.signal.removeEventListener('abort', cancel);
      controller.abort();
    }
  }

  private async part(n: number, signal: AbortSignal): Promise<void> {
    for (;;) {
      this.check(signal);
      this.checkExpiry();
      const url = this.urls.get(n);
      if (!url) throw new UploadError('server', { message: 'The upload URL is missing.' });
      try {
        const etag = await this.put(n, url, signal);
        this.check(signal);
        this.uploaded.set(n, etag);
        this.loaded.set(n, this.size(n));
        this.report();
        this.check(signal);
        return;
      } catch (error) {
        this.check(signal);
        if (!(error instanceof UploadError) || error.kind !== 'expired' || this.refreshed.has(n))
          throw error;
        this.refreshed.add(n);
        await this.refresh([n]);
      }
    }
  }

  private put(n: number, url: string, signal: AbortSignal): Promise<string> {
    this.check(signal);
    this.loaded.set(n, 0);
    return new Promise((resolve, reject) => {
      const xhr = this.options.createXHR?.() ?? new XMLHttpRequest();
      let settled = false;
      const cleanup = () => {
        signal.removeEventListener('abort', cancel);
        xhr.upload.removeEventListener('progress', progress);
        xhr.removeEventListener('load', load);
        xhr.removeEventListener('error', network);
        xhr.removeEventListener('timeout', network);
        xhr.removeEventListener('abort', aborted);
      };
      const fail = (error: unknown) => {
        if (settled) return;
        settled = true;
        cleanup();
        reject(toUploadError(error));
      };
      const aborted = () => {
        fail(new UploadError('aborted'));
      };
      const cancel = () => {
        aborted();
        xhr.abort();
      };
      const network = () => {
        fail(new UploadError('network'));
      };
      const progress = (event: Event) => {
        if (settled || signal.aborted) return;
        const bytes = (event as ProgressEvent).loaded;
        if (!Number.isFinite(bytes)) return;
        this.loaded.set(n, Math.max(0, Math.min(this.size(n), bytes)));
        this.report();
      };
      const load = () => {
        if (settled) return;
        try {
          if (xhr.status < 200 || xhr.status >= 300) {
            fail(
              xhr.status === 401 || xhr.status === 403
                ? new UploadError('expired', { status: xhr.status })
                : toUploadError(
                    new ApiError({
                      kind: xhr.status === 0 ? 'network' : 'server',
                      status: xhr.status,
                    }),
                  ),
            );
            return;
          }
          const etag = xhr.getResponseHeader('ETag') ?? '';
          if (this.mode === 'multipart' && etag.trim() === '') {
            fail(new UploadError('server', { message: 'Storage did not expose the part ETag.' }));
            return;
          }
          settled = true;
          cleanup();
          resolve(etag);
        } catch (error) {
          fail(error);
        }
      };
      signal.addEventListener('abort', cancel, { once: true });
      xhr.upload.addEventListener('progress', progress);
      xhr.addEventListener('load', load);
      xhr.addEventListener('error', network);
      xhr.addEventListener('timeout', network);
      xhr.addEventListener('abort', aborted);
      try {
        this.check(signal);
        xhr.open('PUT', url);
        const contentType = this.options.file.type || 'application/octet-stream';
        if (this.mode === 'single') xhr.setRequestHeader('Content-Type', contentType);
        const start = (n - 1) * this.partSize;
        xhr.send(this.options.file.slice(start, start + this.size(n)));
      } catch (error) {
        fail(error);
      }
    });
  }

  private async complete(): Promise<FileMeta> {
    for (let recoveries = 0; ; recoveries++) {
      this.checkExpiry();
      const body: Schema['CompleteUploadBody'] =
        this.mode === 'single'
          ? {}
          : {
              parts: [...this.uploaded].sort(([a], [b]) => a - b).map(([n, etag]) => ({ n, etag })),
            };
      try {
        const file = await this.api<FileMeta>('POST', '/api/v1/files/uploads/{id}:complete', body);
        return this.ready(file);
      } catch (error) {
        this.check();
        if (
          !(error instanceof ApiError && error.status === 409) &&
          toUploadError(error).kind !== 'network'
        )
          throw error;
        try {
          const file = await this.api<FileMeta>('GET', '/api/v1/files/{id}');
          if (file.status === 'ready') return file;
          if (file.status === 'quarantined') throw new UploadError('quarantined');
        } catch (readError) {
          if (!(readError instanceof ApiError) || readError.status !== 404) throw readError;
        }
        await this.readState();
        if (recoveries >= MAX_COMPLETION_RECOVERIES)
          throw new UploadError('server', {
            message: 'Upload completion could not settle. Try again.',
            cause: error,
          });
        await this.transferWithRecovery();
      }
    }
  }

  private ready(file: FileMeta): FileMeta {
    if (file.status === 'quarantined') throw new UploadError('quarantined');
    if (file.status !== 'ready') throw new UploadError('server');
    return file;
  }
}
