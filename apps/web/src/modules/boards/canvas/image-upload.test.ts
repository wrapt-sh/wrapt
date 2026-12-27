import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { uploadBoardFile } from './image-upload';

const UPLOAD = '0198f0c0-5000-7000-8000-000000000009';
const registered: unknown[] = [];

const server = setupServer(
  http.post('/api/v1/files/uploads', async ({ request }) => {
    registered.push(await request.json());
    return HttpResponse.json(
      {
        upload_id: UPLOAD,
        mode: 'single',
        part_size: 3,
        expires_at: '2026-11-01T09:00:00Z',
        parts: [{ n: 1, url: 'https://store.example/put/board?sig=1' }],
      },
      { status: 201 },
    );
  }),
  http.put('https://store.example/put/board', () => new HttpResponse(null, { status: 200 })),
  http.post('/api/v1/files/uploads/:id\\:complete', () =>
    HttpResponse.json({ id: UPLOAD, filename: 'plan.pdf' }),
  ),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  registered.length = 0;
});
afterAll(() => {
  server.close();
});

describe('uploadBoardFile (BD7a)', () => {
  it('registers an image upload by default', async () => {
    const file = new File(['x'], 'photo.png', { type: 'image/png' });
    await expect(uploadBoardFile('B-3', file)).resolves.toEqual({ id: UPLOAD, name: 'plan.pdf' });
    expect(registered).toEqual([
      {
        filename: 'photo.png',
        content_type: 'image/png',
        size: 1,
        purpose: 'image',
        owner_ref: 'B-3',
      },
    ]);
  });

  it('sends the purpose it is given: a file card uploads as an attachment', async () => {
    const file = new File(['pdf'], 'plan.pdf', { type: 'application/pdf' });
    await uploadBoardFile('B-3', file, 'attachment');
    expect(registered).toEqual([
      {
        filename: 'plan.pdf',
        content_type: 'application/pdf',
        size: 3,
        purpose: 'attachment',
        owner_ref: 'B-3',
      },
    ]);
  });

  it('declares a file without a type as octet-stream', async () => {
    await uploadBoardFile('B-3', new File(['x'], 'notes'), 'attachment');
    expect(registered[0]).toMatchObject({ content_type: 'application/octet-stream' });
  });
});
