import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { MAX_UPLOAD_BYTES, noteFileUrl, uploadNoteFile } from './files';

const UPLOAD = '0198f0c0-5000-7000-8000-000000000001';
const log: string[] = [];
let registered: unknown;
let put: { type: string | null } | undefined;
let putInit: RequestInit | undefined;
let mode: 'single' | 'multipart' = 'single';
let completeStatuses: number[] = [];
let putStatus = 200;

const server = setupServer(
  http.post('/api/v1/files/uploads', async ({ request }) => {
    log.push('register');
    registered = await request.json();
    if (request.headers.get('X-Refuse') === '1') return new HttpResponse(null, { status: 403 });
    return HttpResponse.json(
      {
        upload_id: UPLOAD,
        mode,
        part_size: 3,
        expires_at: '2026-10-25T09:00:00Z',
        parts: [{ n: 1, url: 'https://store.example/put/abc?sig=1' }],
      },
      { status: 201 },
    );
  }),
  http.put('https://store.example/put/abc', ({ request }) => {
    log.push('put');
    put = { type: request.headers.get('Content-Type') };
    return new HttpResponse(null, { status: putStatus });
  }),
  http.post(`/api/v1/files/uploads/:id\\:complete`, () => {
    log.push('complete');
    const status = completeStatuses.shift() ?? 200;
    if (status !== 200)
      return HttpResponse.json(
        { type: 'x', title: 'Conflict', status, code: 'conflict', detail: 'Superseded, retry' },
        { status, headers: { 'Content-Type': 'application/problem+json' } },
      );
    return HttpResponse.json({ id: UPLOAD, filename: 'photo.png' });
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
beforeEach(() => {
  log.length = 0;
  registered = undefined;
  put = undefined;
  putInit = undefined;
  const real = globalThis.fetch;
  vi.spyOn(globalThis, 'fetch').mockImplementation((input, init) => {
    if (init?.method === 'PUT') putInit = init;
    return real(input, init);
  });
  mode = 'single';
  completeStatuses = [];
  putStatus = 200;
});
afterEach(() => {
  vi.restoreAllMocks();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

const file = (name: string, type: string, bytes = 5) =>
  new File([new Uint8Array(bytes)], name, { type });

describe('uploadNoteFile (WK2b D10)', () => {
  it('registers, PUTs once without credentials, completes and returns a harness-file URL', async () => {
    const photo = file('photo.png', 'image/png');
    const result = await uploadNoteFile('N-4', photo);
    expect(log).toEqual(['register', 'put', 'complete']);
    expect(registered).toEqual({
      filename: 'photo.png',
      content_type: 'image/png',
      size: 5,
      purpose: 'image',
      owner_ref: 'N-4',
    });
    expect(put).toEqual({ type: 'image/png' });
    expect(putInit?.credentials).toBe('omit');
    expect(putInit?.body).toBe(photo);
    expect(result).toEqual({ url: `harness-file:${UPLOAD}`, name: 'photo.png' });
  });

  it.each([
    ['a.png', 'image/png', 'image'],
    ['a.jpg', 'image/jpeg', 'image'],
    ['a.gif', 'image/gif', 'image'],
    ['a.webp', 'image/webp', 'image'],
    ['a.avif', 'image/avif', 'image'],
    ['a.svg', 'image/svg+xml', 'attachment'],
    ['a.pdf', 'application/pdf', 'attachment'],
    ['a.bin', '', 'attachment'],
  ])('sends %s (%s) as purpose %s', async (name, type, purpose) => {
    await uploadNoteFile('N-4', file(name, type));
    expect(registered).toMatchObject({ purpose });
    if (type === '') expect(registered).toMatchObject({ content_type: 'application/octet-stream' });
  });

  it('refuses a file over 100 MB before any request', async () => {
    const big = new File([], 'big.bin');
    Object.defineProperty(big, 'size', { value: MAX_UPLOAD_BYTES + 1 });
    await expect(uploadNoteFile('N-4', big)).rejects.toThrow(/100 MB/);
    expect(log).toEqual([]);
  });

  it('retries :complete once on 409 and then succeeds', async () => {
    completeStatuses = [409];
    await uploadNoteFile('N-4', file('photo.png', 'image/png'));
    expect(log).toEqual(['register', 'put', 'complete', 'complete']);
  });

  it('gives up after the second 409 and keeps the server detail', async () => {
    completeStatuses = [409, 409];
    await expect(uploadNoteFile('N-4', file('a.pdf', 'application/pdf'))).rejects.toThrow(
      'Superseded, retry',
    );
    expect(log.filter((l) => l === 'complete')).toHaveLength(2);
  });

  it('refuses a multipart ticket with a message', async () => {
    mode = 'multipart';
    await expect(uploadNoteFile('N-4', file('a.pdf', 'application/pdf'))).rejects.toThrow(
      /multipart/i,
    );
    expect(log).toEqual(['register']);
  });

  it('keeps the server detail of a refused registration', async () => {
    server.use(
      http.post('/api/v1/files/uploads', () => {
        log.push('register');
        return HttpResponse.json(
          {
            type: 'x',
            title: 'Forbidden',
            status: 403,
            code: 'forbidden',
            detail: 'This page is read-only for you.',
          },
          { status: 403, headers: { 'Content-Type': 'application/problem+json' } },
        );
      }),
    );
    await expect(uploadNoteFile('N-4', file('a.pdf', 'application/pdf'))).rejects.toThrow(
      'This page is read-only for you.',
    );
    expect(log).toEqual(['register']);
  });

  it('fails when the store refuses the bytes, without completing', async () => {
    putStatus = 500;
    await expect(uploadNoteFile('N-4', file('a.pdf', 'application/pdf'))).rejects.toThrow(/500/);
    expect(log).toEqual(['register', 'put']);
  });
});

describe('noteFileUrl', () => {
  it('is the content path of the file', () => {
    expect(noteFileUrl(UPLOAD)).toBe(`/api/v1/files/${UPLOAD}/content`);
  });
});
