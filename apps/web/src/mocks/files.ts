/**
 * SV2 uploads and a presigned object store. All error switches live on mockTasks.files. Owners are
 * Tasks (`T-n`), Notes pages (`N-n`, WK2b) or Boards (`B-n`, BD3): a page is readable when the
 * signed-in user has a role in its space and writable (upload, delete) for editors and admins; a
 * board likewise for its editors and owner.
 */
import { http, HttpResponse, type HttpHandler, type JsonBodyType } from 'msw';
import { commitChange } from './realtime';
import { mockBoardRole } from './boards';
import { mockNotes, roleOfNote } from './notes';
import { mockThreadFileRole, mockThreadTakesFiles } from './threads';
import { currentMockSession, currentMockUser } from './state';
import { canReadMockTask, mockTasks, readMockTask } from './tasks';

import {
  mockFiles,
  grants,
  downloads,
  seen,
  type FileMeta,
  type UploadTicket,
  type UploadState,
  type Register,
  type Complete,
  type Refresh,
  type Pending,
} from './file-state';
export {
  mockFiles,
  resetMockFiles,
  type FileMeta,
  type UploadTicket,
  type UploadState,
} from './file-state';

const STORE = 'https://store.wrapt.example';

class Failure extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    readonly extra: Record<string, unknown> = {},
  ) {
    super(code);
  }
}
function invalid(pointer: string, message = 'The value is invalid.', code = 'invalid'): never {
  throw new Failure(422, 'validation_failed', { errors: [{ pointer, code, message }] });
}
function problem(error: Failure) {
  return HttpResponse.json(
    {
      type: `https://wrapt.example/problems/${error.code}`,
      title: error.code,
      status: error.status,
      code: error.code,
      ...error.extra,
    },
    {
      status: error.status,
      headers: { 'Content-Type': 'application/problem+json', 'Cache-Control': 'no-store' },
    },
  );
}
function json(value: JsonBodyType, status = 200, headers: Record<string, string> = {}) {
  return HttpResponse.json(value, { status, headers: { 'Cache-Control': 'no-store', ...headers } });
}
function object(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}
function unknowns(body: Record<string, unknown>, allowed: readonly string[]) {
  for (const key of Object.keys(body))
    if (!allowed.includes(key)) invalid(`/${key}`, 'Unknown field.');
}
const stamp = () => new Date().toISOString();
const noContent = () =>
  new HttpResponse(null, { status: 204, headers: { 'Cache-Control': 'no-store' } });

async function handle(
  request: Request,
  action: (body: Record<string, unknown>) => Response | Promise<Response>,
): Promise<Response> {
  try {
    const session = currentMockSession();
    if (!session) throw new Failure(401, 'unauthenticated');
    if (mockTasks.files.unavailable) throw new Failure(503, 'service_unavailable');
    if (
      !['GET', 'HEAD'].includes(request.method) &&
      request.headers.get('X-CSRF-Token') !== session.csrfToken
    )
      throw new Failure(403, 'forbidden');
    const raw = request.method === 'GET' ? '' : await request.text();
    let body: unknown;
    try {
      body = raw ? JSON.parse(raw) : {};
    } catch {
      throw new Failure(400, 'invalid_json');
    }
    if (!object(body)) invalid('/', 'Use a JSON object.');
    const key = request.headers.get('Idempotency-Key');
    const scope = `${session.userId}:${key ?? ''}`;
    const fingerprint = `${request.method}:${new URL(request.url).pathname}:${JSON.stringify(body)}`;
    const replay = key && request.method !== 'GET' ? seen.get(scope) : undefined;
    if (replay) {
      if (replay.fingerprint !== fingerprint || request.method !== 'DELETE')
        throw new Failure(409, 'conflict', {
          detail:
            'This response cannot be replayed. Read the upload or file state, or retry with a new key.',
        });
      return noContent();
    }
    if (request.method !== 'GET') {
      const failure = mockTasks.files.failWrites;
      if (failure && failure.times > 0) {
        failure.times -= 1;
        throw new Failure(failure.status, failure.status >= 500 ? 'internal' : 'forbidden');
      }
    }
    const response = await action(body);
    if (key && request.method !== 'GET' && (response.ok || response.status === 409))
      seen.set(scope, { fingerprint, status: response.status });
    return response;
  } catch (error) {
    if (error instanceof Failure) return problem(error);
    throw error;
  }
}
const NOTE_REF = /^N-\d+$/;
const BOARD_REF = /^B-\d+$/;
const THREAD_REF = /^TH-\d+$/;
/** The Notes role of the signed-in user on page `ref`, or `undefined` when the page is not visible. */
function noteRole(ref: string) {
  const note = mockNotes.notes.get(ref);
  const userId = currentMockSession()?.userId;
  const role =
    note && mockNotes.spaces.has(note.spaceId) && userId ? roleOfNote(note, userId) : null;
  return note && note.deletedAt === null && role !== null ? role : undefined;
}
function canReadOwner(ref: string): boolean {
  if (NOTE_REF.test(ref)) return noteRole(ref) !== undefined;
  if (BOARD_REF.test(ref)) return mockBoardRole(ref) !== undefined;
  if (THREAD_REF.test(ref))
    return mockThreadFileRole(ref, currentMockSession()?.userId) !== undefined;
  const task = mockTasks.items.get(ref);
  return task !== undefined && canReadMockTask(task);
}
function owner(ref: string, action: 'read' | 'upload' | 'delete' = 'read') {
  if (NOTE_REF.test(ref)) {
    const role = noteRole(ref);
    if (role === undefined) throw new Failure(404, 'not_found');
    if (action !== 'read' && role !== 'editor' && role !== 'admin')
      throw new Failure(403, 'forbidden', {
        detail: 'You can read this page but not change it.',
      });
    return;
  }
  if (BOARD_REF.test(ref)) {
    const role = mockBoardRole(ref);
    if (role === undefined) throw new Failure(404, 'not_found');
    if (action !== 'read' && role !== 'editor' && role !== 'owner')
      throw new Failure(403, 'forbidden', {
        detail: 'You can read this board but not change it.',
      });
    return;
  }
  if (THREAD_REF.test(ref)) {
    // Threads' attachment policy (TC6): the owner and collaborators upload and delete.
    const role = mockThreadFileRole(ref, currentMockSession()?.userId);
    if (role === undefined) throw new Failure(404, 'not_found');
    if (action !== 'read' && role !== 'owner' && role !== 'collaborator')
      throw new Failure(403, 'forbidden', {
        detail: 'You can read this thread but not post in it.',
      });
    if (action === 'upload' && !mockThreadTakesFiles(ref))
      throw new Failure(403, 'forbidden', { detail: 'This thread takes no new files.' });
    return;
  }
  const task = readMockTask(ref);
  if (!task) throw new Failure(404, 'not_found');
  if (action === 'delete' && currentMockUser()?.role === 'guest')
    throw new Failure(403, 'forbidden');
  if (action === 'upload' && task.archived_at)
    throw new Failure(409, 'conflict', {
      detail: 'The owner is archived and accepts no new files.',
    });
}
function pending(id: string): Pending {
  const upload = mockFiles.uploads.get(id);
  if (!upload || upload.creator !== currentMockSession()?.userId)
    throw new Failure(404, 'not_found');
  owner(upload.owner_ref);
  return upload;
}
function expire(upload: Pending): boolean {
  if (Date.parse(upload.expires_at) > Date.now()) return false;
  const meta = mockFiles.items.get(upload.upload_id);
  if (meta?.status === 'pending') meta.status = 'deleted';
  return true;
}
function requirePending(upload: Pending) {
  if (expire(upload) || mockFiles.items.get(upload.upload_id)?.status !== 'pending')
    throw new Failure(404, 'not_found');
  owner(upload.owner_ref, 'upload');
}
function urls(upload: Pending, parts: number[]) {
  return parts.map((n) => {
    if (!Number.isInteger(n) || n < 1 || n > upload.part_count)
      invalid('/parts', 'Part numbers must belong to this upload.');
    const token = crypto.randomUUID();
    const expires = Math.min(Date.now() + 3_600_000, Date.parse(upload.expires_at));
    grants.set(token, { upload: upload.upload_id, n, expires });
    return {
      n,
      url: `${STORE}/uploads/${upload.upload_id}/${String(n)}?token=${token}&expires=${String(expires)}`,
    };
  });
}
function state(upload: Pending): UploadState {
  if (expire(upload) || mockFiles.items.get(upload.upload_id)?.status !== 'pending')
    throw new Failure(404, 'not_found');
  return {
    upload_id: upload.upload_id,
    file_id: upload.upload_id,
    mode: upload.mode,
    status: mockFiles.items.get(upload.upload_id)?.status ?? 'deleted',
    part_size: upload.part_size,
    part_count: upload.part_count,
    uploaded_parts: [...upload.parts.values()]
      .sort((a, b) => a.n - b.n)
      .map(({ n, etag, size }) => ({ n, etag, size })),
    expires_at: upload.expires_at,
  };
}
function file(id: string): FileMeta {
  const meta = mockFiles.items.get(id);
  if (!meta || meta.status !== 'ready') throw new Failure(404, 'not_found');
  owner(meta.owner_ref);
  return meta;
}
function sniff(bytes: Uint8Array, declared: string): string {
  if (
    bytes[0] === 137 &&
    bytes[1] === 80 &&
    bytes[2] === 78 &&
    bytes[3] === 71 &&
    bytes[4] === 13 &&
    bytes[5] === 10
  )
    return 'image/png';
  if (bytes[0] === 255 && bytes[1] === 216 && bytes[2] === 255) return 'image/jpeg';
  const text = new TextDecoder().decode(bytes.slice(0, 12));
  if (text.startsWith('GIF87a') || text.startsWith('GIF89a')) return 'image/gif';
  if (text.startsWith('RIFF') && text.endsWith('WEBP')) return 'image/webp';
  if (text.startsWith('%PDF-')) return 'application/pdf';
  if (['text/plain', 'text/csv', 'text/markdown', 'application/json'].includes(declared)) {
    try {
      new TextDecoder('utf-8', { fatal: true }).decode(bytes);
      return declared;
    } catch {
      /* Binary content is not trusted as text. */
    }
  }
  return 'application/octet-stream';
}
async function digest(bytes: Uint8Array<ArrayBuffer>): Promise<string> {
  return Array.from(new Uint8Array(await crypto.subtle.digest('SHA-256', bytes)), (b) =>
    b.toString(16).padStart(2, '0'),
  ).join('');
}
function emit(meta: FileMeta, event: 'uploaded' | 'removed') {
  commitChange(
    [
      `entity:${meta.owner_ref}`,
      ...(NOTE_REF.test(meta.owner_ref) || BOARD_REF.test(meta.owner_ref)
        ? []
        : ['collection:tasks']),
    ],
    {
      ref: meta.owner_ref,
      event_type: `files.file.${event}`,
      op: 'updated',
    },
  );
}

/** Absolute store routes intentionally sit outside the API handler-path inventory. */
export const fileHandlers: HttpHandler[] = [
  http.post<never, Register, UploadTicket>('/api/v1/files/uploads', ({ request }) =>
    handle(request, (body) => {
      unknowns(body, ['owner_ref', 'filename', 'content_type', 'size', 'sha256', 'purpose']);
      if (typeof body.owner_ref !== 'string' || !/^[A-Z]+-\d+$/.test(body.owner_ref))
        invalid('/owner_ref');
      owner(body.owner_ref, 'upload');
      if (typeof body.filename !== 'string') invalid('/filename');
      const filename = Array.from(body.filename.split(/[\\/]/).at(-1) ?? '')
        .filter((c) => c.charCodeAt(0) >= 32 && c.charCodeAt(0) !== 127)
        .join('')
        .trim();
      if (!filename || Array.from(filename).length > 255) invalid('/filename');
      if (
        typeof body.content_type !== 'string' ||
        !/^[\w!#$&^.+-]+\/[\w!#$&^.+-]+$/.test(body.content_type)
      )
        invalid('/content_type');
      if (typeof body.size !== 'number' || !Number.isSafeInteger(body.size) || body.size < 0)
        invalid('/size');
      if (body.size > mockTasks.files.maxBytes)
        invalid('/size', 'The file is above the upload size limit.', 'too_large');
      if (!['attachment', 'image'].includes(String(body.purpose))) invalid('/purpose');
      if (
        body.sha256 != null &&
        (typeof body.sha256 !== 'string' || !/^[0-9a-f]{64}$/.test(body.sha256))
      )
        invalid('/sha256');
      const mode = body.size <= mockTasks.files.singleLimitBytes ? 'single' : 'multipart';
      if (mode === 'multipart' && body.sha256 != null)
        invalid('/sha256', 'SHA-256 is accepted only for single uploads.');
      const upload_id = crypto.randomUUID();
      const created_at = stamp();
      const declared = { ...body, filename } as Register;
      const upload: Pending = {
        upload_id,
        owner_ref: body.owner_ref,
        creator: currentMockSession()?.userId ?? '',
        mode,
        part_size: mode === 'single' ? Math.max(1, body.size) : mockTasks.files.partSize,
        part_count: mode === 'single' ? 1 : Math.ceil(body.size / mockTasks.files.partSize),
        expires_at: new Date(Date.now() + 86_400_000).toISOString(),
        declared,
        parts: new Map(),
      };
      const meta: FileMeta = {
        id: upload_id,
        owner_ref: upload.owner_ref,
        purpose: declared.purpose,
        filename,
        content_type: declared.content_type,
        size_bytes: declared.size,
        sha256: declared.sha256 ?? null,
        status: 'pending',
        legal_hold: false,
        created_at,
        created_by: upload.creator,
        agent_ref: null,
        content_url: `/api/v1/files/${upload_id}/content`,
      };
      mockFiles.uploads.set(upload_id, upload);
      mockFiles.items.set(upload_id, meta);
      const ticket: UploadTicket = {
        upload_id,
        mode,
        part_size: upload.part_size,
        parts: urls(
          upload,
          Array.from({ length: upload.part_count }, (_, i) => i + 1),
        ),
        expires_at: upload.expires_at,
      };
      return json(ticket, 201, { Location: `/api/v1/files/uploads/${upload_id}` });
    }),
  ),
  http.get<{ id: string }>('/api/v1/files/uploads/:id', ({ params, request }) =>
    handle(request, () => json(state(pending(params.id)))),
  ),
  http.post<{ id: string }, Refresh>('/api/v1/files/uploads/:id\\:refresh', ({ params, request }) =>
    handle(request, (body) => {
      unknowns(body, ['parts']);
      const upload = pending(params.id);
      requirePending(upload);
      if (mockTasks.files.expirePartUrls) {
        for (const grant of grants.values()) grant.expires = 0;
        mockTasks.files.expirePartUrls = false;
      }
      if (
        body.parts != null &&
        (!Array.isArray(body.parts) ||
          body.parts.length === 0 ||
          body.parts.length > 10_000 ||
          body.parts.some((n) => !Number.isInteger(n)))
      )
        invalid('/parts');
      const parts =
        (body.parts as number[] | undefined) ??
        Array.from({ length: upload.part_count }, (_, i) => i + 1).filter(
          (n) => !upload.parts.has(n),
        );
      return json({
        parts: urls(
          upload,
          [...new Set(parts)].sort((a, b) => a - b),
        ),
        expires_at: upload.expires_at,
      });
    }),
  ),
  http.post<{ id: string }, Complete>(
    '/api/v1/files/uploads/:id\\:complete',
    ({ params, request }) =>
      handle(request, async (body) => {
        unknowns(body, ['parts']);
        const upload = pending(params.id);
        const existing = mockFiles.items.get(upload.upload_id);
        if (existing?.status === 'ready') return json(existing);
        requirePending(upload);
        if (mockTasks.files.supersedeCompletions > 0) {
          mockTasks.files.supersedeCompletions -= 1;
          return problem(
            new Failure(409, 'conflict', {
              detail: 'The completion attempt was superseded, retry with a new key.',
            }),
          );
        }
        if (body.parts != null && !Array.isArray(body.parts)) invalid('/parts');
        const parts = body.parts as Complete['parts'];
        if (upload.mode === 'single' && parts && parts.length > 0)
          invalid('/parts', 'Single uploads do not accept multipart manifests.');
        if (upload.mode === 'single' && upload.parts.size === 0)
          throw new Failure(409, 'conflict', { detail: 'Nothing has been uploaded yet.' });
        if (upload.mode === 'multipart' && upload.parts.size !== upload.part_count)
          invalid('/parts', 'Upload all parts before completing.');
        if (upload.mode === 'multipart') {
          if (
            !parts ||
            parts.length !== upload.part_count ||
            new Set(parts.map((p) => p.n)).size !== upload.part_count
          )
            invalid('/parts', 'Supply every part exactly once.');
          for (const part of parts)
            if (!object(part) || upload.parts.get(part.n)?.etag !== part.etag)
              invalid('/parts', 'ETags must match the uploaded parts.');
        }
        const content = new Uint8Array(upload.declared.size);
        for (let n = 1; n <= upload.part_count; n += 1) {
          const part = upload.parts.get(n);
          const size = Math.min(
            upload.part_size,
            upload.declared.size - (n - 1) * upload.part_size,
          );
          if (!part || part.size !== size)
            invalid('/size', 'Part sizes do not match the declaration.');
          content.set(part.bytes, (n - 1) * upload.part_size);
        }
        const hash = upload.mode === 'single' ? await digest(content) : null;
        if (upload.declared.sha256 && upload.declared.sha256 !== hash)
          invalid('/sha256', 'The SHA-256 does not match the uploaded bytes.');
        const content_type = sniff(content, upload.declared.content_type);
        if (
          upload.declared.purpose === 'image' &&
          !['image/png', 'image/jpeg', 'image/gif', 'image/webp'].includes(content_type)
        )
          invalid('/purpose', 'An image must contain a supported raster image.');
        if (!existing) throw new Failure(404, 'not_found');
        const meta: FileMeta = {
          ...existing,
          content_type,
          sha256: upload.declared.sha256 ?? null,
          status: 'ready',
        };
        mockFiles.items.set(meta.id, meta);
        mockFiles.content.set(meta.id, content);
        emit(meta, 'uploaded');
        if (mockTasks.files.publishedCompletionConflicts > 0) {
          mockTasks.files.publishedCompletionConflicts -= 1;
          return problem(
            new Failure(409, 'conflict', {
              detail: 'Read the ready file to recover the completion result.',
            }),
          );
        }
        return json(meta);
      }),
  ),
  http.get<{ id: string }>('/api/v1/files/:id', ({ params, request }) =>
    handle(request, () => json(file(params.id))),
  ),
  http.delete<{ id: string }>('/api/v1/files/:id', ({ params, request }) =>
    handle(request, () => {
      const meta = file(params.id);
      owner(meta.owner_ref, 'delete');
      if (meta.legal_hold)
        throw new Failure(409, 'conflict', { detail: 'A legal hold prevents removal.' });
      meta.status = 'deleted';
      mockFiles.content.delete(meta.id);
      emit(meta, 'removed');
      return noContent();
    }),
  ),
  http.get<{ id: string }>('/api/v1/files/:id/content', ({ params, request }) =>
    handle(request, () => {
      const meta = file(params.id);
      const token = crypto.randomUUID();
      const expires = Date.now() + 300_000;
      downloads.set(token, { id: meta.id, expires });
      return new HttpResponse(null, {
        status: 302,
        headers: {
          Location: `${STORE}/content/${meta.id}?token=${token}&expires=${String(expires)}`,
          'Cache-Control': 'no-store',
          'Referrer-Policy': 'no-referrer',
        },
      });
    }),
  ),
  http.put<{ id: string; n: string }>(`${STORE}/uploads/:id/:n`, async ({ params, request }) => {
    try {
      if (mockTasks.files.expirePartUrls) {
        for (const grant of grants.values()) grant.expires = 0;
        mockTasks.files.expirePartUrls = false;
      }
      const token = new URL(request.url).searchParams.get('token') ?? '';
      const grant = grants.get(token);
      if (
        !grant ||
        grant.upload !== params.id ||
        grant.n !== Number(params.n) ||
        grant.expires <= Date.now()
      )
        throw new Failure(403, 'forbidden', { detail: 'The presigned URL expired.' });
      const upload = mockFiles.uploads.get(params.id);
      if (!upload || expire(upload)) throw new Failure(403, 'forbidden');
      const content = new Uint8Array(await request.arrayBuffer());
      const etag = `"${await digest(content)}"`;
      upload.parts.set(grant.n, { n: grant.n, etag, size: content.byteLength, bytes: content });
      return new HttpResponse(null, {
        status: 200,
        headers: {
          ETag: etag,
          'Access-Control-Allow-Origin': '*',
          'Access-Control-Expose-Headers': 'ETag',
        },
      });
    } catch (error) {
      if (error instanceof Failure) return problem(error);
      throw error;
    }
  }),
  http.get<{ id: string }>(`${STORE}/content/:id`, ({ params, request }) => {
    const grant = downloads.get(new URL(request.url).searchParams.get('token') ?? '');
    const meta = mockFiles.items.get(params.id);
    const content = mockFiles.content.get(params.id);
    if (
      !grant ||
      grant.id !== params.id ||
      grant.expires <= Date.now() ||
      !meta ||
      !content ||
      meta.status !== 'ready'
    )
      return problem(new Failure(404, 'not_found'));
    if (!canReadOwner(meta.owner_ref)) return problem(new Failure(404, 'not_found'));
    const inline =
      /^(image|video|audio)\//.test(meta.content_type) && meta.content_type !== 'image/svg+xml';
    return new HttpResponse(content, {
      headers: {
        'Content-Type': meta.content_type,
        'Content-Disposition': `${inline ? 'inline' : 'attachment'}; filename*=UTF-8''${encodeURIComponent(meta.filename)}`,
        'Cache-Control': 'no-store',
      },
    });
  }),
];
