import type { components } from '../generated/schema.ts';
import type { FetchResultLike } from '../query/index.ts';
import type { UploadRequest, UploadRequestOptions, UploadRequestPath, UploadXHR } from './index.ts';

type Schema = components['schemas'];
export type Call = {
  method: 'GET' | 'POST';
  path: UploadRequestPath;
  options: UploadRequestOptions;
};

export function result<T>(data: T, status = 200): FetchResultLike<T> {
  return { data, response: new Response(null, { status }) };
}

export function failure(status: number, detail = 'Request refused'): FetchResultLike<never> {
  return {
    error: { type: '/problems/upload', title: 'Upload failed', code: 'upload', status, detail },
    response: new Response(null, { status }),
  };
}

export class FilesServer {
  readonly calls: Call[] = [];
  readonly parts = new Map<number, Schema['UploadedPart']>();
  readonly id = '019a1200-0000-7000-8000-000000000001';
  mode: Schema['UploadMode'] = 'single';
  partSize = 16 * 1024 ** 2;
  size = 5;
  expires = new Date(Date.now() + 86_400_000).toISOString();
  override?: (call: Call) => FetchResultLike | undefined | Promise<FetchResultLike | undefined>;

  get count() {
    return this.mode === 'single' ? 1 : Math.ceil(this.size / this.partSize);
  }

  urls(parts = Array.from({ length: this.count }, (_, i) => i + 1), fresh = false) {
    return parts.map((n) => ({
      n,
      url: `https://store.wrapt.example/uploads/${this.id}/${String(n)}${fresh ? '?fresh=1' : ''}`,
    }));
  }

  meta(): Schema['FileMeta'] {
    return {
      id: this.id,
      owner_ref: 'T-1',
      purpose: 'attachment',
      filename: 'brief.txt',
      content_type: 'text/plain',
      size_bytes: this.size,
      status: 'ready',
      legal_hold: false,
      created_at: new Date().toISOString(),
      created_by: '019a1200-0000-7000-8000-000000000002',
      content_url: `/api/v1/files/${this.id}/content`,
    };
  }

  state(): Schema['UploadState'] {
    return {
      upload_id: this.id,
      file_id: this.id,
      mode: this.mode,
      status: 'pending',
      part_count: this.count,
      part_size: this.mode === 'single' ? this.size : this.partSize,
      uploaded_parts: [...this.parts.values()],
      expires_at: this.expires,
    };
  }

  readonly request: UploadRequest = async <T>(
    method: 'GET' | 'POST',
    path: UploadRequestPath,
    options: UploadRequestOptions = {},
  ): Promise<FetchResultLike<T>> => {
    const call = { method, path, options };
    this.calls.push(call);
    const overridden = await this.override?.(call);
    if (overridden) return overridden as FetchResultLike<T>;
    let data: unknown;
    if (path === '/api/v1/files/uploads') {
      data = {
        upload_id: this.id,
        mode: this.mode,
        part_size: this.mode === 'single' ? this.size : this.partSize,
        parts: this.urls(),
        expires_at: this.expires,
      } satisfies Schema['UploadTicket'];
    } else if (path === '/api/v1/files/uploads/{id}') data = this.state();
    else if (path === '/api/v1/files/uploads/{id}:refresh') {
      const body = options.body as Schema['RefreshUploadBody'];
      data = {
        parts: this.urls(body.parts ?? undefined, true),
        expires_at: this.expires,
      } satisfies Schema['UploadUrls'];
    } else if (path === '/api/v1/files/uploads/{id}:complete') data = this.meta();
    else data = this.meta();
    return result(data as T, path === '/api/v1/files/uploads' ? 201 : 200);
  };

  callsTo(suffix: string) {
    return this.calls.filter((call) => call.path.endsWith(suffix));
  }
}

export class FakeXHR extends EventTarget implements UploadXHR {
  readonly upload = new EventTarget();
  readonly headers = new Map<string, string>();
  status = 0;
  method = '';
  url = '';
  body: Blob | undefined;
  aborted = false;
  settled = false;
  etag: string | null = null;

  constructor(private readonly transport: FakeStore) {
    super();
  }

  get part() {
    return Number(new URL(this.url).pathname.split('/').at(-1));
  }

  open(method: string, url: string) {
    this.method = method;
    this.url = url;
  }

  setRequestHeader(name: string, value: string) {
    this.headers.set(name, value);
  }

  getResponseHeader(name: string) {
    return name.toLowerCase() === 'etag' ? this.etag : null;
  }

  send(body: Blob) {
    this.body = body;
    this.transport.sent.push(this);
    this.transport.maxActive = Math.max(this.transport.maxActive, this.transport.active.length);
    queueMicrotask(() => {
      if (this.settled) return;
      if (this.transport.onSend) this.transport.onSend(this);
      else if (this.transport.auto) this.respond();
    });
  }

  progress(loaded: number) {
    this.upload.dispatchEvent(
      Object.assign(new Event('progress'), { loaded, lengthComputable: true }),
    );
  }

  respond(status = 200, etag: string | null = `"part-${String(this.part)}"`) {
    if (this.settled) return;
    this.settled = true;
    this.status = status;
    this.etag = etag;
    if (status >= 200 && status < 300 && this.body) {
      this.transport.server.parts.set(this.part, {
        n: this.part,
        etag: etag ?? '',
        size: this.body.size,
      });
    }
    this.dispatchEvent(new Event('load'));
  }

  fail(event = 'error') {
    if (this.settled) return;
    this.settled = true;
    this.dispatchEvent(new Event(event));
  }

  abort() {
    if (this.settled) return;
    this.aborted = true;
    this.fail('abort');
  }
}

export class FakeStore {
  readonly sent: FakeXHR[] = [];
  auto = true;
  maxActive = 0;
  onSend?: (xhr: FakeXHR) => void;

  constructor(readonly server: FilesServer) {}

  get active() {
    return this.sent.filter((xhr) => !xhr.settled);
  }

  readonly createXHR = () => new FakeXHR(this);
}

const block = new Blob([new Uint8Array(1024 ** 2)]);
export const multipartFile = new File(
  [...Array.from({ length: 100 }, () => block), '1234567'],
  'large.bin',
);
