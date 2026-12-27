import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it } from 'vitest';
import {
  addMember,
  boardLifecycle,
  boardQuery,
  boardsQuery,
  createBoard,
  createFolder,
  deleteFolder,
  duplicateBoard,
  foldersQuery,
  linkPreview,
  listBoards,
  markOpened,
  membersQuery,
  moveBoard,
  patchBoard,
  renameFolder,
  saveAsTemplate,
  removeMember,
  setMemberRole,
  setStar,
  templatesQuery,
  trashBoard,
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
  return HttpResponse.json({ key: 'B-9', items: [], next_cursor: null });
};
const noContent = async ({ request }: { request: Request }) => {
  await record(request);
  return new HttpResponse(null, { status: 204 });
};

const server = setupServer(
  http.get('/api/v1/boards', ok),
  http.post('/api/v1/boards', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ key: 'B-9' }, { status: 201 });
  }),
  http.get('/api/v1/boards/:key', ok),
  http.patch('/api/v1/boards/:key', ok),
  http.delete('/api/v1/boards/:key', noContent),
  http.post('/api/v1/boards/:key\\:archive', ok),
  http.post('/api/v1/boards/:key\\:unarchive', ok),
  http.post('/api/v1/boards/:key\\:restore', ok),
  http.post('/api/v1/boards/:key\\:duplicate', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ key: 'B-10' }, { status: 201 });
  }),
  http.post('/api/v1/boards/:key\\:opened', noContent),
  http.post('/api/v1/boards/:key\\:star', noContent),
  http.post('/api/v1/boards/:key\\:unstar', noContent),
  http.post('/api/v1/boards/:key\\:saveAsTemplate', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ key: 'B-30' }, { status: 201 });
  }),
  http.get('/api/v1/boards/:key/members', ok),
  http.post('/api/v1/boards/:key/members', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ principal: 'u1', role: 'editor' }, { status: 201 });
  }),
  http.patch('/api/v1/boards/:key/members/:principal', ok),
  http.delete('/api/v1/boards/:key/members/:principal', noContent),
  http.get('/api/v1/board-templates', ok),
  http.get('/api/v1/board-folders', ok),
  http.post('/api/v1/board-folders', async ({ request }) => {
    await record(request);
    return HttpResponse.json({ id: 'f-1', name: 'Plans', version: 1 }, { status: 201 });
  }),
  http.patch('/api/v1/board-folders/:id', ok),
  http.delete('/api/v1/board-folders/:id', noContent),
  http.post('/api/v1/boards/:key/link-preview', async ({ request }) => {
    await record(request);
    return HttpResponse.json({
      url: 'https://docs.example/a',
      title: 'Docs',
      site: 'Example Docs',
      status: 'loaded',
    });
  }),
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

describe('boards query keys (ADR-0021)', () => {
  it('keys the entity by its ref', () => {
    expect(boardQuery('B-4').queryKey).toEqual(['boards', 'entity', 'B-4']);
  });

  it('puts the lists in collection boards, told apart by filter, sort and search', () => {
    expect(boardsQuery({ filter: 'mine', sort: 'edited', q: ' plan ' }).queryKey).toEqual([
      'boards',
      'list',
      'boards',
      { filter: 'mine', sort: 'edited', q: 'plan' },
    ]);
  });

  it('keys the templates and the members as auxiliary data', () => {
    expect(templatesQuery().queryKey).toEqual(['boards', 'aux', 'templates']);
    expect(membersQuery('B-4').queryKey).toEqual(['boards', 'aux', 'members', 'B-4']);
  });
});

describe('boards requests (BD3 T1)', () => {
  it('serialises filter, sort and search of the list to the query', async () => {
    await listBoards({ filter: 'starred', sort: 'title', q: ' plan ' });
    expect(seen[0]?.method).toBe('GET');
    expect(seen[0]?.path).toBe('/api/v1/boards');
    expect(new URLSearchParams(seen[0]?.search).toString()).toBe(
      'filter=starred&sort=title&q=plan&limit=50',
    );
  });

  it('sends the cursor of the next page, and follows next_cursor from one page to the next', async () => {
    await listBoards({ filter: 'all', sort: 'opened', q: '' }, undefined, 'abc');
    expect(new URLSearchParams(seen[0]?.search).get('cursor')).toBe('abc');
    const options = boardsQuery({ filter: 'all', sort: 'opened', q: '' });
    expect(options.initialPageParam).toBeNull();
    expect(options.getNextPageParam({ items: [], next_cursor: 'next-1' })).toBe('next-1');
    expect(options.getNextPageParam({ items: [], next_cursor: null })).toBeUndefined();
  });

  it('asks for the boards of one project when it is given, and keys the list by it (PJ5)', async () => {
    await listBoards({ filter: 'all', sort: 'opened', q: '' }, undefined, null, 'halcyon');
    expect(new URLSearchParams(seen[0]?.search).get('project')).toBe('halcyon');
    const query = { filter: 'all', sort: 'opened', q: '' } as const;
    expect(JSON.stringify(boardsQuery(query, 'halcyon').queryKey)).toContain('"project":"halcyon"');
    expect(JSON.stringify(boardsQuery(query).queryKey)).not.toContain('project');
  });

  it('sends no q for a blank search', async () => {
    await listBoards({ filter: 'all', sort: 'opened', q: '   ' });
    expect(new URLSearchParams(seen[0]?.search).has('q')).toBe(false);
    expect(new URLSearchParams(seen[0]?.search).get('filter')).toBe('all');
  });

  it('creates with an Idempotency-Key and the body as given', async () => {
    await createBoard({ title: 'Retro', template: 'retro' }, 'key-create');
    const [r] = seen;
    expect(r?.method).toBe('POST');
    expect(r?.path).toBe('/api/v1/boards');
    expect(r?.headers.get('Idempotency-Key')).toBe('key-create');
    expect(r?.body).toEqual({ title: 'Retro', template: 'retro' });
  });

  it('generates an Idempotency-Key when none is given', async () => {
    await createBoard({});
    expect(seen[0]?.headers.get('Idempotency-Key')).toMatch(/\S/);
  });

  it('patches as merge-patch with the Idempotency-Key and the If-Match it is given', async () => {
    await patchBoard('B-9', { title: 'Renamed', data_class: null }, 'key-patch', '"3"');
    const [r] = seen;
    expect(r?.method).toBe('PATCH');
    expect(r?.path).toBe('/api/v1/boards/B-9');
    expect(r?.headers.get('Content-Type')).toContain('application/merge-patch+json');
    expect(r?.headers.get('Idempotency-Key')).toBe('key-patch');
    expect(r?.headers.get('If-Match')).toBe('"3"');
    expect(r?.body).toEqual({ title: 'Renamed', data_class: null });
  });

  it('patches without If-Match when none is given', async () => {
    await patchBoard('B-9', { title: 'Renamed' }, 'key-patch-2');
    expect(seen[0]?.headers.has('If-Match')).toBe(false);
  });

  it('trashes with DELETE and an Idempotency-Key', async () => {
    await trashBoard('B-9', 'key-trash');
    expect(seen[0]).toMatchObject({ method: 'DELETE', path: '/api/v1/boards/B-9' });
    expect(seen[0]?.headers.get('Idempotency-Key')).toBe('key-trash');
  });

  it('sends the lifecycle commands, duplicate and opened', async () => {
    await boardLifecycle('archive', 'B-9', 'k1');
    await boardLifecycle('unarchive', 'B-9', 'k2');
    await boardLifecycle('restore', 'B-9', 'k3');
    await duplicateBoard('B-9', { title: 'Copy' }, 'k4');
    await markOpened('B-9', 'k5');
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      'POST /api/v1/boards/B-9:archive',
      'POST /api/v1/boards/B-9:unarchive',
      'POST /api/v1/boards/B-9:restore',
      'POST /api/v1/boards/B-9:duplicate',
      'POST /api/v1/boards/B-9:opened',
    ]);
    expect(seen[3]?.body).toEqual({ title: 'Copy' });
  });

  it('stars and unstars with the :star and :unstar commands', async () => {
    await setStar('B-9', true, 'k1');
    await setStar('B-9', false, 'k2');
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      'POST /api/v1/boards/B-9:star',
      'POST /api/v1/boards/B-9:unstar',
    ]);
    expect(seen.every((s) => s.headers.has('Idempotency-Key'))).toBe(true);
  });

  it('saves a board as a template with :saveAsTemplate', async () => {
    const template = await saveAsTemplate('B-9', { title: 'Retro', category: 'Company' }, 'k1');
    expect(template.key).toBe('B-30');
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      'POST /api/v1/boards/B-9:saveAsTemplate',
    ]);
    expect(seen[0]?.body).toEqual({ title: 'Retro', category: 'Company' });
    expect(seen[0]?.headers.get('Idempotency-Key')).toBe('k1');
  });

  it('adds, re-roles and removes members', async () => {
    await addMember('B-9', { principal: 'u1', role: 'editor' }, 'k1');
    await setMemberRole('B-9', 'u1', 'viewer', 'k2');
    await removeMember('B-9', 'u1', 'k3');
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      'POST /api/v1/boards/B-9/members',
      'PATCH /api/v1/boards/B-9/members/u1',
      'DELETE /api/v1/boards/B-9/members/u1',
    ]);
    expect(seen[0]?.body).toEqual({ principal: 'u1', role: 'editor' });
    expect(seen[1]?.body).toEqual({ role: 'viewer' });
  });
});

describe('folders requests (BD7b C6)', () => {
  it('keys the folders as auxiliary data and the list by folder', () => {
    expect(foldersQuery().queryKey).toEqual(['boards', 'aux', 'folders']);
    expect(boardsQuery({ filter: 'all', sort: 'opened', q: '' }).queryKey).toEqual([
      'boards',
      'list',
      'boards',
      { filter: 'all', sort: 'opened', q: '' },
    ]);
    expect(boardsQuery({ filter: 'all', sort: 'opened', q: '', folder: 'none' }).queryKey).toEqual([
      'boards',
      'list',
      'boards',
      { filter: 'all', sort: 'opened', q: '', folder: 'none' },
    ]);
  });

  it('carries the current project in the folders key, so a switch is another list', () => {
    expect(foldersQuery('halcyon').queryKey).toEqual(['boards', 'aux', 'folders', 'halcyon']);
    expect(foldersQuery('halcyon').queryKey).not.toEqual(foldersQuery('orion').queryKey);
    expect(foldersQuery('halcyon').queryKey).not.toEqual(foldersQuery().queryKey);
  });

  it('sends the folder of the list: an id, none, and nothing for all boards', async () => {
    await listBoards({ filter: 'all', sort: 'opened', q: '', folder: 'f-1' });
    await listBoards({ filter: 'all', sort: 'opened', q: '', folder: 'none' });
    await listBoards({ filter: 'all', sort: 'opened', q: '' });
    expect(seen.map((s) => new URLSearchParams(s.search).get('folder'))).toEqual([
      'f-1',
      'none',
      null,
    ]);
  });

  it('creates a folder with the name and an Idempotency-Key', async () => {
    const folder = await createFolder('Plans', 'k-new');
    expect(folder.id).toBe('f-1');
    expect(seen[0]).toMatchObject({ method: 'POST', path: '/api/v1/board-folders' });
    expect(seen[0]?.body).toEqual({ name: 'Plans' });
    expect(seen[0]?.headers.get('Idempotency-Key')).toBe('k-new');
  });

  it('renames with the version read as If-Match', async () => {
    await renameFolder({ id: 'f-1', version: 3 }, 'Roadmaps', 'k-rename');
    expect(seen[0]).toMatchObject({ method: 'PATCH', path: '/api/v1/board-folders/f-1' });
    expect(seen[0]?.body).toEqual({ name: 'Roadmaps' });
    expect(seen[0]?.headers.get('If-Match')).toBe('"3"');
    expect(seen[0]?.headers.get('Idempotency-Key')).toBe('k-rename');
  });

  it('deletes with the version read as If-Match', async () => {
    await deleteFolder({ id: 'f-1', version: 4 }, 'k-del');
    expect(seen[0]).toMatchObject({ method: 'DELETE', path: '/api/v1/board-folders/f-1' });
    expect(seen[0]?.headers.get('If-Match')).toBe('"4"');
    expect(seen[0]?.headers.get('Idempotency-Key')).toBe('k-del');
  });

  it('moves a board with a merge-patch of folder_id, null to take it out', async () => {
    await moveBoard({ key: 'B-9', version: 2 }, 'f-1', 'k-in');
    await moveBoard({ key: 'B-9', version: 3 }, null, 'k-out');
    expect(seen.map((s) => `${s.method} ${s.path}`)).toEqual([
      'PATCH /api/v1/boards/B-9',
      'PATCH /api/v1/boards/B-9',
    ]);
    expect(seen[0]?.body).toEqual({ folder_id: 'f-1' });
    expect(seen[1]?.body).toEqual({ folder_id: null });
    expect(seen[0]?.headers.get('If-Match')).toBe('"2"');
    expect(seen[1]?.headers.get('Content-Type')).toContain('application/merge-patch+json');
  });
});

describe('link preview request (BD7a)', () => {
  it('posts the url to the board and returns the preview', async () => {
    const result = await linkPreview('B-9', 'https://docs.example/a');
    expect(seen[0]?.method).toBe('POST');
    expect(seen[0]?.path).toBe('/api/v1/boards/B-9/link-preview');
    expect(seen[0]?.body).toEqual({ url: 'https://docs.example/a' });
    expect(seen[0]?.headers.get('Idempotency-Key')).toBeTruthy();
    expect(result).toMatchObject({ title: 'Docs', site: 'Example Docs', status: 'loaded' });
  });
});
