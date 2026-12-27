import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import {
  attachNote,
  createNote,
  createSpace,
  detachNote,
  editsQuery,
  fetchContent,
  moveNote,
  noteQuery,
  patchNote,
  recentQuery,
  restoreNote,
  revertEdit,
  spacesQuery,
  trashNote,
  trashQuery,
  treeQuery,
} from './requests';

interface Seen {
  method: string;
  path: string;
  search: string;
  headers: Headers;
  body: unknown;
}
const seen: Seen[] = [];
const record = async (request: Request): Promise<void> => {
  const text = await request.text();
  const url = new URL(request.url);
  seen.push({
    method: request.method,
    path: url.pathname,
    search: url.search,
    headers: request.headers,
    body: text === '' ? undefined : (JSON.parse(text) as unknown),
  });
};
const ok = async ({ request }: { request: Request }) => {
  await record(request);
  return HttpResponse.json({ key: 'N-9', items: [], body: '# Hi' });
};

const server = setupServer(
  http.post('/api/v1/notes', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ key: 'N-9' }, { status: 201 });
  }),
  http.patch('/api/v1/notes/:key', ok),
  http.delete('/api/v1/notes/:key', async ({ request }) => {
    await record(request);
    return new HttpResponse(null, { status: 204 });
  }),
  http.post('/api/v1/notes/:key\\:move', ok),
  http.post('/api/v1/notes/:key\\:restore', ok),
  http.post('/api/v1/notes/:key\\:attach', ok),
  http.post('/api/v1/notes/:key\\:detach', ok),
  http.post('/api/v1/notes/spaces', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ id: 's1' }, { status: 201 });
  }),
  http.post('/api/v1/notes/:key/edits/:id\\:revert', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ reverted: 1, conflicts: [] });
  }),
  http.get('/api/v1/notes/:key/content', ok),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  seen.length = 0;
});
afterAll(() => {
  server.close();
});

describe('notes query keys (WK2b D1, ADR-0021)', () => {
  it('keys the entity by its ref', () => {
    expect(noteQuery('N-4').queryKey).toEqual(['notes', 'entity', 'N-4']);
  });

  it('puts the lists in collection notes so collection:notes changes refetch them', () => {
    expect(spacesQuery().queryKey).toEqual(['notes', 'list', 'notes', { view: 'spaces' }]);
    expect(treeQuery('s1').queryKey).toEqual([
      'notes',
      'list',
      'notes',
      { view: 'tree', space: 's1' },
    ]);
    expect(recentQuery().queryKey).toEqual(['notes', 'list', 'notes', { view: 'recent' }]);
    expect(trashQuery().queryKey).toEqual(['notes', 'list', 'notes', { view: 'trash' }]);
  });

  it('keys the agent edits as auxiliary data of the page', () => {
    expect(editsQuery('N-4').queryKey).toEqual(['notes', 'aux', 'edits', 'N-4']);
  });
});

describe('notes requests', () => {
  it('creates with an Idempotency-Key, the body as given and no If-Match', async () => {
    await createNote({ space_id: 's1', title: 'Untitled', parent: 'N-2' }, 'key-create');
    const [r] = seen;
    expect(r?.method).toBe('POST');
    expect(r?.path).toBe('/api/v1/notes');
    expect(r?.headers.get('Idempotency-Key')).toBe('key-create');
    expect(r?.headers.has('If-Match')).toBe(false);
    expect(r?.body).toEqual({ space_id: 's1', title: 'Untitled', parent: 'N-2' });
  });

  it('generates an Idempotency-Key when none is given', async () => {
    await createNote({ space_id: 's1' });
    expect(seen[0]?.headers.get('Idempotency-Key')).toMatch(/\S/);
  });

  it('patches as merge-patch with the Idempotency-Key and no If-Match', async () => {
    await patchNote('N-9', { title: 'Renamed', icon: null }, 'key-patch');
    const [r] = seen;
    expect(r?.path).toBe('/api/v1/notes/N-9');
    expect(r?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    expect(r?.headers.get('Idempotency-Key')).toBe('key-patch');
    expect(r?.headers.has('If-Match')).toBe(false);
    expect(r?.body).toEqual({ title: 'Renamed', icon: null });
  });

  it('trashes with DELETE and restores with :restore', async () => {
    await trashNote('N-9', 'key-trash');
    await restoreNote('N-9', 'key-restore');
    expect(seen.map((s) => [s.method, s.path])).toEqual([
      ['DELETE', '/api/v1/notes/N-9'],
      ['POST', '/api/v1/notes/N-9:restore'],
    ]);
    expect(seen.map((s) => s.headers.get('Idempotency-Key'))).toEqual(['key-trash', 'key-restore']);
    expect(seen.every((s) => !s.headers.has('If-Match'))).toBe(true);
  });

  it('moves with :move and the confirmation flag', async () => {
    await moveNote('N-9', { space_id: 's2', confirm_visibility_change: true }, 'key-move');
    const [r] = seen;
    expect(r?.path).toBe('/api/v1/notes/N-9:move');
    expect(r?.headers.get('Idempotency-Key')).toBe('key-move');
    expect(r?.body).toEqual({ space_id: 's2', confirm_visibility_change: true });
  });

  it('attaches and detaches a target ref', async () => {
    await attachNote('N-9', 'T-1', 'k1');
    await detachNote('N-9', 'T-1', 'k2');
    expect(seen.map((s) => [s.path, s.body])).toEqual([
      ['/api/v1/notes/N-9:attach', { target: 'T-1' }],
      ['/api/v1/notes/N-9:detach', { target: 'T-1' }],
    ]);
  });

  it('creates a space', async () => {
    await createSpace({ name: 'Research', kind: 'restricted' }, 'key-space');
    const [r] = seen;
    expect(r?.path).toBe('/api/v1/notes/spaces');
    expect(r?.headers.get('Idempotency-Key')).toBe('key-space');
    expect(r?.body).toEqual({ name: 'Research', kind: 'restricted' });
  });

  it('reverts an agent edit by its id', async () => {
    const result = await revertEdit('N-9', 'e-1', 'key-revert');
    expect(seen[0]?.path).toBe('/api/v1/notes/N-9/edits/e-1:revert');
    expect(seen[0]?.headers.get('Idempotency-Key')).toBe('key-revert');
    expect(result).toEqual({ reverted: 1, conflicts: [] });
  });

  it('reads the content as Markdown with the given window parameters', async () => {
    const content = await fetchContent('N-9', { block_ids: true });
    expect(seen[0]?.path).toBe('/api/v1/notes/N-9/content');
    expect(new URLSearchParams(seen[0]?.search).get('format')).toBe('markdown');
    expect(new URLSearchParams(seen[0]?.search).get('block_ids')).toBe('true');
    expect(content.body).toBe('# Hi');
  });
});
