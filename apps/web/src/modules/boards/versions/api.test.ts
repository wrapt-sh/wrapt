import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import { errorDetail } from '../errors';
import {
  deleteVersion,
  portableToItems,
  restoreVersion,
  saveVersion,
  versionDetailQuery,
  versionsQuery,
} from './api';

interface Seen {
  method: string;
  path: string;
  headers: Headers;
  body: unknown;
}
const seen: Seen[] = [];
const record = async (request: Request): Promise<void> => {
  const text = await request.text();
  seen.push({
    method: request.method,
    path: new URL(request.url).pathname,
    headers: request.headers,
    body: text === '' ? undefined : (JSON.parse(text) as unknown),
  });
};

const server = setupServer(
  http.get('/api/v1/boards/:key/versions', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ items: [] });
  }),
  http.post('/api/v1/boards/:key/versions', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ id: 'v1', kind: 'manual', label: 'Draft' }, { status: 201 });
  }),
  http.delete('/api/v1/boards/:key/versions/:id', async ({ request }) => {
    await record(request);
    return new HttpResponse(null, { status: 204 });
  }),
  http.post('/api/v1/boards/:key/versions/:id\\:restore', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ version_id: 'v1', restored: 1, changed: 2, removed: 3 });
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  seen.length = 0;
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

describe('versions requests (BD4 T9)', () => {
  it('keys the list by the module and the board, as auxiliary data', () => {
    expect(versionsQuery('B-4').queryKey).toEqual(['boards', 'aux', 'versions', 'B-4']);
    expect(versionsQuery('B-5').queryKey).not.toEqual(versionsQuery('B-4').queryKey);
  });

  it('saves with the trimmed name and an Idempotency-Key', async () => {
    const version = await saveVersion('B-9', '  Draft  ', 'key-save');
    expect(version.label).toBe('Draft');
    expect(seen[0]).toMatchObject({ method: 'POST', path: '/api/v1/boards/B-9/versions' });
    expect(seen[0]?.body).toEqual({ label: 'Draft' });
    expect(seen[0]?.headers.get('Idempotency-Key')).toBe('key-save');
  });

  it('generates an Idempotency-Key when none is given', async () => {
    await saveVersion('B-9', 'Draft');
    expect(seen[0]?.headers.get('Idempotency-Key')).toMatch(/\S/);
  });

  it('deletes and restores by id', async () => {
    await deleteVersion('B-9', 'v1', 'k-del');
    const outcome = await restoreVersion('B-9', 'v1', 'k-restore');
    expect(outcome).toMatchObject({ restored: 1, changed: 2, removed: 3 });
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      'DELETE /api/v1/boards/B-9/versions/v1',
      'POST /api/v1/boards/B-9/versions/v1:restore',
    ]);
    expect(seen.map((s) => s.headers.get('Idempotency-Key'))).toEqual(['k-del', 'k-restore']);
  });

  it('throws a refusal with the server detail, as requests.ts does', async () => {
    server.use(
      http.post('/api/v1/boards/:key/versions', () =>
        HttpResponse.json(
          {
            type: 'https://wrapt.example/problems/conflict',
            title: 'Conflict',
            status: 409,
            code: 'conflict',
            detail: 'A board keeps at most 100 versions; delete one first.',
          },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } },
        ),
      ),
    );
    const failure: unknown = await saveVersion('B-9', 'One more').catch((e: unknown) => e);
    expect(errorDetail(failure, 'fallback')).toBe(
      'A board keeps at most 100 versions; delete one first.',
    );
  });

  it('keys a version detail by board and version, as auxiliary data', () => {
    expect(versionDetailQuery('B-4', 'v1').queryKey).toEqual([
      'boards',
      'aux',
      'version',
      { ref: 'B-4', id: 'v1' },
    ]);
    expect(versionDetailQuery('B-4', 'v2').queryKey).not.toEqual(
      versionDetailQuery('B-4', 'v1').queryKey,
    );
  });

  it('converts the portable items of a version to engine items', () => {
    const items = portableToItems([
      {
        id: 'itemAAAAAAAA',
        t: 'sticky',
        x: 10,
        y: 20,
        w: 100,
        h: 80,
        r: 0,
        s: {},
        d: {},
        text: 'Saved text',
      },
    ]);
    expect(items).toHaveLength(1);
    expect(items[0]).toMatchObject({ id: 'itemAAAAAAAA', t: 'sticky', text: 'Saved text' });
    expect(items[0]?.g.slice(0, 4)).toEqual([10, 20, 100, 80]);
  });

  it('refuses items that are not acceptable portable JSON', () => {
    expect(() => portableToItems([{ id: 'itemAAAAAAAA', t: 'nope' }])).toThrow();
  });
});
