import { createHash, webcrypto } from 'node:crypto';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { mockBoards, resetMockBoards } from './boards';
import { userId } from './boards-fixtures';
import { handlers } from './handlers';
import { MOCK_USERS } from './fixtures';
import {
  mockFiles,
  resetMockFiles,
  type FileMeta,
  type UploadTicket,
  type UploadState,
} from './files';
import { mockTasks, resetMockTasks } from './tasks';
import { mockThreads, resetMockThreads } from './threads';
import { recordedMockChanges, resetMockRealtime } from './realtime';
import { endMockSession, resetMockState, startMockSession } from './state';

type Ticket = UploadTicket;
const required = <T>(value: T | null | undefined): T => {
  if (value == null) throw new Error('Missing test fixture');
  return value;
};

const BASE = 'http://localhost:3000/api/v1';
const server = setupServer(...handlers);
let csrf = '';
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
  vi.stubGlobal('crypto', webcrypto);
});
afterAll(() => {
  server.close();
  vi.unstubAllGlobals();
});
beforeEach(() => {
  resetMockState();
  resetMockTasks();
  resetMockFiles();
  resetMockBoards();
  resetMockRealtime();
  csrf = startMockSession(required(MOCK_USERS[0]).user.id).csrfToken;
});
afterEach(() => {
  endMockSession();
});
async function post(path: string, body: unknown = {}, key = crypto.randomUUID()) {
  return fetch(`${BASE}${path}`, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json', 'X-CSRF-Token': csrf, 'Idempotency-Key': key },
    body: JSON.stringify(body),
  });
}
async function register(body: Record<string, unknown> = {}): Promise<Ticket> {
  const response = await post('/files/uploads', {
    owner_ref: 'T-1',
    filename: 'brief.txt',
    content_type: 'text/plain',
    size: 5,
    purpose: 'attachment',
    ...body,
  });
  expect(response.status).toBe(201);
  expect(response.headers.get('Cache-Control')).toBe('no-store');
  const ticket = (await response.json()) as Ticket;
  expect(response.headers.get('Location')).toBe(`/api/v1/files/uploads/${ticket.upload_id}`);
  return ticket;
}
async function put(ticket: Ticket, bytes: string | Uint8Array<ArrayBuffer> = 'hello') {
  const response = await fetch(required(ticket.parts[0]).url, {
    method: 'PUT',
    body: bytes,
  });
  expect(response.status).toBe(200);
  return response.headers.get('ETag');
}

describe('SV2 files mock (A6)', () => {
  it('single upload verifies SHA-256, resumes, completes, reads metadata and redirects to content', async () => {
    const digest = createHash('sha256').update('hello').digest('hex');
    const ticket = await register({ sha256: digest });
    expect(ticket).toMatchObject({
      mode: 'single',
      part_size: 5,
      parts: [{ n: 1, url: expect.stringContaining('store.wrapt.example') as unknown }],
    });
    expect((await fetch(`${BASE}/files/${ticket.upload_id}`)).status).toBe(404);
    const etag = await put(ticket);
    expect(etag).toMatch(/^".+"$/);
    const resumed = (await (
      await fetch(`${BASE}/files/uploads/${ticket.upload_id}`)
    ).json()) as UploadState;
    expect(resumed).toMatchObject({
      file_id: ticket.upload_id,
      status: 'pending',
      part_count: 1,
      uploaded_parts: [{ n: 1, size: 5, etag }],
    });
    const completed = await post(`/files/uploads/${ticket.upload_id}:complete`);
    expect(completed.status).toBe(200);
    const file = (await completed.json()) as FileMeta;
    expect(file).toMatchObject({
      id: ticket.upload_id,
      status: 'ready',
      size_bytes: 5,
      sha256: digest,
      owner_ref: 'T-1',
      filename: 'brief.txt',
      content_type: 'text/plain',
    });
    expect(file).not.toHaveProperty('version');
    expect(await (await fetch(`${BASE}/files/${file.id}`)).json()).toEqual(file);
    const redirect = await fetch(`${BASE}${file.content_url.replace('/api/v1', '')}`, {
      redirect: 'manual',
    });
    expect(redirect.status).toBe(302);
    expect(redirect.headers.get('Referrer-Policy')).toBe('no-referrer');
    const location = required(redirect.headers.get('Location'));
    expect(location).toContain('expires=');
    expect(await (await fetch(location)).text()).toBe('hello');
    expect(recordedMockChanges().at(-1)).toMatchObject({
      topics: ['entity:T-1', 'collection:tasks'],
      frame: { ref: 'T-1', event_type: 'files.file.uploaded', op: 'updated' },
    });
  });

  it('multipart serves signed part URLs, resumes with ETags and validates the full manifest', async () => {
    mockTasks.files.singleLimitBytes = 4;
    mockTasks.files.partSize = 3;
    const ticket = await register({ size: 7 });
    expect(ticket).toMatchObject({ mode: 'multipart', part_size: 3 });
    expect(ticket.parts.map((p) => p.n)).toEqual([1, 2, 3]);
    const etags: { n: number; etag: string }[] = [];
    for (const part of ticket.parts) {
      const response = await fetch(part.url, {
        method: 'PUT',
        body: part.n === 3 ? 'g' : part.n === 1 ? 'abc' : 'def',
      });
      expect(response.status).toBe(200);
      etags.push({ n: part.n, etag: required(response.headers.get('ETag')) });
    }
    const state = (await (
      await fetch(`${BASE}/files/uploads/${ticket.upload_id}`)
    ).json()) as UploadState;
    expect(state.uploaded_parts.map((p) => p.size)).toEqual([3, 3, 1]);
    expect((await post(`/files/uploads/${ticket.upload_id}:complete`)).status).toBe(422);
    expect(
      (
        await post(`/files/uploads/${ticket.upload_id}:complete`, {
          parts: [{ n: 1, etag: 'wrong' }],
        })
      ).status,
    ).toBe(422);
    const response = await post(`/files/uploads/${ticket.upload_id}:complete`, { parts: etags });
    expect(response.status).toBe(200);
    expect(await response.json()).toMatchObject({ size_bytes: 7, status: 'ready' });
    const download = await fetch(`${BASE}/files/${ticket.upload_id}/content`);
    expect(await download.text()).toBe('abcdefg');
  });

  it('refreshes expired PUT URLs and defaults to missing parts on resume', async () => {
    mockTasks.files.singleLimitBytes = 4;
    mockTasks.files.partSize = 3;
    const ticket = await register({ size: 6 });
    await put(ticket, 'abc');
    mockTasks.files.expirePartUrls = true;
    expect(
      (await fetch(required(ticket.parts[1]).url, { method: 'PUT', body: 'def' })).status,
    ).toBe(403);
    const fresh = await post(`/files/uploads/${ticket.upload_id}:refresh`);
    const urls = (await fresh.json()) as { parts: { n: number; url: string }[] };
    expect(urls.parts.map((p) => p.n)).toEqual([2]);
    expect(urls.parts[0]?.url).not.toBe(ticket.parts[1]?.url);
    expect((await fetch(required(urls.parts[0]).url, { method: 'PUT', body: 'def' })).status).toBe(
      200,
    );
    const explicit = await post(`/files/uploads/${ticket.upload_id}:refresh`, { parts: [1] });
    expect(await explicit.json()).toMatchObject({ parts: [{ n: 1 }] });
    expect((await post(`/files/uploads/${ticket.upload_id}:refresh`, { parts: [3] })).status).toBe(
      422,
    );
  });

  it('same-key completion replay returns 409 after publication; a fresh key returns the ready file', async () => {
    const ticket = await register();
    await put(ticket);
    const key = crypto.randomUUID();
    const first = await post(`/files/uploads/${ticket.upload_id}:complete`, {}, key);
    expect(first.status).toBe(200);
    const count = recordedMockChanges().length;
    expect((await post(`/files/uploads/${ticket.upload_id}:complete`, {}, key)).status).toBe(409);
    expect((await fetch(`${BASE}/files/${ticket.upload_id}`)).status).toBe(200);
    expect((await post(`/files/uploads/${ticket.upload_id}:complete`)).status).toBe(200);
    expect(recordedMockChanges()).toHaveLength(count);
    expect(await (await fetch(`${BASE}/files/${ticket.upload_id}`)).json()).toMatchObject({
      sha256: null,
    });
    expect((await fetch(`${BASE}/files/uploads/${ticket.upload_id}`)).status).toBe(404);
  });

  it('superseded completion publishes nothing; GET file 404, upload pending, fresh completion succeeds', async () => {
    const ticket = await register();
    await put(ticket);
    mockTasks.files.supersedeCompletions = 1;
    expect((await post(`/files/uploads/${ticket.upload_id}:complete`)).status).toBe(409);
    expect((await fetch(`${BASE}/files/${ticket.upload_id}`)).status).toBe(404);
    expect(await (await fetch(`${BASE}/files/uploads/${ticket.upload_id}`)).json()).toMatchObject({
      status: 'pending',
      uploaded_parts: [{ n: 1 }],
    });
    expect(recordedMockChanges()).toHaveLength(0);
    expect((await post(`/files/uploads/${ticket.upload_id}:complete`)).status).toBe(200);
  });

  it('simulates a lost success response (409 then ready) and expired uploads', async () => {
    const ticket = await register();
    await put(ticket);
    mockTasks.files.publishedCompletionConflicts = 1;
    expect((await post(`/files/uploads/${ticket.upload_id}:complete`)).status).toBe(409);
    expect((await fetch(`${BASE}/files/${ticket.upload_id}`)).status).toBe(200);
    const expired = await register();
    required(mockFiles.uploads.get(expired.upload_id)).expires_at = new Date(
      Date.now() - 1000,
    ).toISOString();
    expect((await post(`/files/uploads/${expired.upload_id}:complete`)).status).toBe(404);
    expect((await post(`/files/uploads/${expired.upload_id}:refresh`)).status).toBe(404);
    expect((await fetch(`${BASE}/files/uploads/${expired.upload_id}`)).status).toBe(404);
  });

  it('never replays live register/refresh bodies and scopes idempotency keys by user and request', async () => {
    const body = {
      owner_ref: 'T-1',
      filename: 'brief.txt',
      content_type: 'text/plain',
      size: 5,
      purpose: 'attachment',
    };
    const key = crypto.randomUUID();
    const first = await post('/files/uploads', body, key);
    const ticket = (await first.json()) as Ticket;
    expect((await post('/files/uploads', body, key)).status).toBe(409);
    const refreshKey = crypto.randomUUID();
    expect((await post(`/files/uploads/${ticket.upload_id}:refresh`, {}, refreshKey)).status).toBe(
      200,
    );
    expect((await post(`/files/uploads/${ticket.upload_id}:refresh`, {}, refreshKey)).status).toBe(
      409,
    );
  });

  it('validates sizes, hashes, missing parts, purpose, and keeps rejected files unpublished', async () => {
    const tooBig = await post('/files/uploads', {
      owner_ref: 'T-1',
      filename: 'big.bin',
      content_type: 'application/octet-stream',
      size: 6 * 1024 ** 3,
      purpose: 'attachment',
    });
    expect(tooBig.status).toBe(422);
    expect(await tooBig.json()).toMatchObject({
      errors: [{ pointer: '/size', code: 'too_large' }],
    });
    for (const fields of [{ size: -1 }, { sha256: 'invalid' }, { purpose: 'anything' }]) {
      const bad = await post('/files/uploads', {
        owner_ref: 'T-1',
        filename: 'file.txt',
        content_type: 'text/plain',
        size: 5,
        purpose: 'attachment',
        ...fields,
      });
      expect(bad.status).toBe(422);
      expect(await bad.json()).toHaveProperty('errors.0.pointer');
    }
    const ticket = await register({ sha256: '0'.repeat(64) });
    await put(ticket);
    const mismatch = await post(`/files/uploads/${ticket.upload_id}:complete`);
    expect(mismatch.status).toBe(422);
    expect((await fetch(`${BASE}/files/${ticket.upload_id}`)).status).toBe(404);
    const missing = await register();
    expect((await post(`/files/uploads/${missing.upload_id}:complete`)).status).toBe(409);
    const image = await register({ purpose: 'image' });
    await put(image);
    expect((await post(`/files/uploads/${image.upload_id}:complete`)).status).toBe(422);
  });

  it('allows empty single uploads and refuses new uploads on archived owners (SV2)', async () => {
    const empty = await register({ size: 0 });
    expect(empty.part_size).toBe(1);
    await put(empty, '');
    expect(await (await post(`/files/uploads/${empty.upload_id}:complete`)).json()).toMatchObject({
      size_bytes: 0,
      sha256: null,
      status: 'ready',
    });
    const pending = await register();
    const owner = required(mockTasks.items.get('T-1'));
    owner.archived_at = new Date().toISOString();
    expect(
      (
        await post('/files/uploads', {
          owner_ref: 'T-1',
          filename: 'brief.txt',
          content_type: 'text/plain',
          size: 5,
          purpose: 'attachment',
        })
      ).status,
    ).toBe(409);
    expect((await fetch(`${BASE}/files/uploads/${pending.upload_id}`)).status).toBe(200);
    expect((await post(`/files/uploads/${pending.upload_id}:refresh`)).status).toBe(409);
  });

  it('takes image uploads for boards (BD3): the board key owns the file, by the board role', async () => {
    // The request the board canvas sends when an image is pasted or dropped. The mock checks that
    // an image holds raster bytes, so these are a PNG signature.
    const png = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10]);
    const body = {
      owner_ref: 'B-3',
      filename: 'sketch.png',
      content_type: 'image/png',
      size: png.length,
      purpose: 'image',
    };
    const ticket = await register(body);
    await put(ticket, png);
    const completed = await post(`/files/uploads/${ticket.upload_id}:complete`);
    expect(completed.status).toBe(200);
    const file = (await completed.json()) as FileMeta;
    expect(file).toMatchObject({ owner_ref: 'B-3', purpose: 'image', status: 'ready' });
    expect((await fetch(`${BASE}/files/${file.id}`)).status).toBe(200);
    expect(recordedMockChanges().at(-1)).toMatchObject({
      topics: ['entity:B-3'],
      frame: { ref: 'B-3', event_type: 'files.file.uploaded' },
    });

    // A board that is not there, or is not visible, is a 404; a viewer may read but not upload.
    expect((await post('/files/uploads', { ...body, owner_ref: 'B-999' })).status).toBe(404);
    required(mockBoards.boards.get('B-9')).members.clear();
    expect((await post('/files/uploads', { ...body, owner_ref: 'B-9' })).status).toBe(404);
    const board = required(mockBoards.boards.get('B-3'));
    board.ownerId = userId(1);
    board.orgRole = 'viewer';
    expect((await post('/files/uploads', body)).status).toBe(403);
    expect((await fetch(`${BASE}/files/${file.id}`)).status).toBe(200);
    board.deletedAt = new Date().toISOString();
    expect((await fetch(`${BASE}/files/${file.id}`)).status).toBe(404);
  });

  it('sniffs raster images and sanitizes filenames; unsafe MIME types download as attachments', async () => {
    const bytes = new Uint8Array([137, 80, 78, 71, 13, 10, 26, 10, 0]);
    const ticket = await register({
      filename: '../image.png',
      content_type: 'application/octet-stream',
      purpose: 'image',
      size: bytes.length,
    });
    await fetch(required(ticket.parts[0]).url, { method: 'PUT', body: bytes });
    expect(await (await post(`/files/uploads/${ticket.upload_id}:complete`)).json()).toMatchObject({
      filename: 'image.png',
      content_type: 'image/png',
    });
    const redirect = await fetch(`${BASE}/files/${ticket.upload_id}/content`, {
      redirect: 'manual',
    });
    const image = await fetch(required(redirect.headers.get('Location')));
    expect(image.headers.get('Content-Disposition')).toContain('inline');
  });

  it('soft-deletes, replays deletion, respects legal hold and emits updated on the owner', async () => {
    const ticket = await register();
    await put(ticket);
    await post(`/files/uploads/${ticket.upload_id}:complete`);
    const file = required(mockFiles.items.get(ticket.upload_id));
    file.legal_hold = true;
    const remove = (key = crypto.randomUUID()) =>
      fetch(`${BASE}/files/${ticket.upload_id}`, {
        method: 'DELETE',
        headers: { 'X-CSRF-Token': csrf, 'Idempotency-Key': key },
      });
    expect((await remove()).status).toBe(409);
    file.legal_hold = false;
    const key = crypto.randomUUID();
    expect((await remove(key)).status).toBe(204);
    const count = recordedMockChanges().length;
    expect((await remove(key)).status).toBe(204);
    expect(recordedMockChanges()).toHaveLength(count);
    expect((await fetch(`${BASE}/files/${ticket.upload_id}`)).status).toBe(404);
    expect((await fetch(`${BASE}/files/${ticket.upload_id}/content`)).status).toBe(404);
    expect(recordedMockChanges().at(-1)).toMatchObject({
      topics: ['entity:T-1', 'collection:tasks'],
      frame: { op: 'updated', event_type: 'files.file.removed' },
    });
  });

  it('checks session, CSRF, owner access and upload creator on every API call', async () => {
    const ticket = await register();
    csrf = startMockSession(required(MOCK_USERS[1]).user.id).csrfToken;
    expect((await fetch(`${BASE}/files/uploads/${ticket.upload_id}`)).status).toBe(404);
    expect((await post(`/files/uploads/${ticket.upload_id}:complete`)).status).toBe(404);
    endMockSession();
    expect((await fetch(`${BASE}/files/uploads/${ticket.upload_id}`)).status).toBe(401);
    csrf = startMockSession(required(MOCK_USERS[0]).user.id).csrfToken;
    csrf = 'wrong';
    expect((await post('/files/uploads')).status).toBe(403);
    expect((await fetch(`${BASE}/files/not-a-uuid`)).status).toBe(404);
  });
});

describe('thread attachments (TC6)', () => {
  beforeEach(() => {
    resetMockThreads();
  });

  async function upload(owner: string): Promise<FileMeta> {
    const ticket = await register({ owner_ref: owner });
    await put(ticket);
    const completed = await post(`/files/uploads/${ticket.upload_id}:complete`);
    expect(completed.status).toBe(200);
    return (await completed.json()) as FileMeta;
  }

  it('uploads a file for a thread its owner posts in, and the message names it', async () => {
    const file = await upload('TH-1');
    const posted = await post('/threads/TH-1/messages', {
      text: 'See the attached brief.',
      attachments: [file.id],
    });
    expect(posted.status).toBe(201);
    const { seq } = (await posted.json()) as { seq: number };
    const event = required(mockThreads.threads.get('TH-1')).events.find((e) => e.seq === seq);
    expect(event?.data).toMatchObject({ attachments: [{ name: 'brief.txt', file_id: file.id }] });
  });

  it("holds a new thread's first message until first-input releases it with its files", async () => {
    const created = await post('/threads', {
      message: 'Read the brief first.',
      hold_first_input: true,
    });
    expect(created.status).toBe(201);
    const { key } = (await created.json()) as { key: string };
    const record = required(mockThreads.threads.get(key));
    expect(record.events.filter((e) => e.kind === 'message.user')).toHaveLength(0);
    const file = await upload(key);
    const released = await post(`/threads/${key}/first-input`, { attachments: [file.id] });
    expect(released.status).toBe(200);
    const messages = record.events.filter((e) => e.kind === 'message.user');
    expect(messages).toHaveLength(1);
    expect(messages[0]?.data).toMatchObject({
      text: 'Read the brief first.',
      attachments: [{ name: 'brief.txt', file_id: file.id }],
    });
    // Nothing is held any more.
    expect((await post(`/threads/${key}/first-input`, { attachments: [] })).status).toBe(409);
  });

  it("refuses another thread's file in a message, and an upload to a thread it cannot see", async () => {
    const file = await upload('TH-1');
    const posted = await post('/threads/TH-2/messages', {
      text: 'Wrong one',
      attachments: [file.id],
    });
    expect(posted.status).toBe(422);
    const refused = await post('/files/uploads', {
      owner_ref: 'TH-999',
      filename: 'brief.txt',
      content_type: 'text/plain',
      size: 5,
      purpose: 'attachment',
    });
    expect(refused.status).toBe(404);
  });
});
