import { afterEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from './fixtures';
import { mockBoards, resetMockBoards } from './boards';
import { endMockSession, startMockSession } from './state';
import { gwen, maya, mockServer, request, required, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface BoardDto {
  key: string;
  ref: string;
  title: string;
  description: string;
  version: number;
  owner_id: string;
  visibility: string;
  org_role: string;
  my_role: string | null;
  starred: boolean;
  is_template: boolean;
  source: { kind: string; ref?: string } | null;
  item_count: number;
  last_opened_at: string | null;
  archived_at: string | null;
  deleted_at: string | null;
}
interface PageDto {
  items: BoardDto[];
  next_cursor: string | null;
}
interface TemplateDto {
  id: string;
  kind: string;
  title: string;
  category: string;
  preview: { shapes: { t: string }[] } | null;
  ref: string | null;
  editable: boolean;
}
interface MemberDto {
  principal: string;
  role: string;
}
interface Problem {
  code: string;
  status: number;
  errors?: { pointer: string }[];
}

mockServer(resetMockBoards);
afterEach(() => {
  endMockSession();
});

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const get = async <T>(path: string): Promise<T> => json<T>(await request(path));
const keys = (page: PageDto): string[] => page.items.map((b) => b.key);
const list = async (query = ''): Promise<PageDto> => get<PageDto>(`boards${query}`);
const asTom = (): void => {
  startMockSession(tom);
};
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `k-${String((counter += 1))}` });
const post = (path: string, body?: unknown) => request(path, 'POST', body, key());
const del = (path: string) => request(path, 'DELETE', undefined, key());
const patch = (path: string, body: unknown, headers: Record<string, string> = {}) =>
  request(path, 'PATCH', body, { ...key(), ...headers });

describe('mock mode shows Boards (BD3 T1)', () => {
  it('turns boards.enabled on in the bootstrap and lists the module', async () => {
    const bootstrap = await get<{ features: string[]; modules: string[] }>('bootstrap');
    expect(bootstrap.features).toContain('boards.enabled');
    expect(bootstrap.modules).toContain('boards');
  });
});

describe('the list: filters, search and sort', () => {
  it('lists live boards that are not templates, the last opened first', async () => {
    const page = await list();
    // Maya opened B-7 on Oct 24 and B-3 on Oct 23 and B-11 on Oct 22; the rest by last edit.
    expect(keys(page)).toEqual(['B-7', 'B-3', 'B-11', 'B-14', 'B-12', 'B-9']);
    expect(page.next_cursor).toBeNull();
    const seven = page.items.find((b) => b.key === 'B-7');
    expect(seven).toMatchObject({ ref: 'B-7', title: 'Sprint 41 retro', my_role: 'owner' });
    expect(seven?.starred).toBe(true);
  });

  it('shows Mine as the boards the caller owns', async () => {
    expect(keys(await list('?filter=mine'))).toEqual(['B-7', 'B-3']);
  });

  it('shows Starred as the boards the caller starred', async () => {
    expect(keys(await list('?filter=starred'))).toEqual(['B-7', 'B-11', 'B-12']);
  });

  it('shows Templates as the template boards, Archived and Trash apart', async () => {
    expect(keys(await list('?filter=templates'))).toEqual(['B-20']);
    expect(keys(await list('?filter=archived'))).toEqual(['B-5']);
    expect(keys(await list('?filter=trash'))).toEqual(['B-4']);
  });

  it('searches titles case-insensitively', async () => {
    expect(keys(await list('?q=STORY'))).toEqual(['B-11']);
    expect(keys(await list('?filter=mine&q=retro'))).toEqual(['B-7']);
    expect(keys(await list('?q=zzz'))).toEqual([]);
  });

  it('sorts by edited, created and title', async () => {
    expect(keys(await list('?sort=edited'))).toEqual(['B-7', 'B-14', 'B-12', 'B-11', 'B-9', 'B-3']);
    const created = ['B-7', 'B-14', 'B-12', 'B-9', 'B-11', 'B-3'];
    expect(keys(await list('?sort=created'))).toEqual(created);
    expect(keys(await list('?sort=title'))).toEqual(['B-9', 'B-14', 'B-12', 'B-3', 'B-7', 'B-11']);
  });

  it('pages with a limit and a cursor', async () => {
    const first = await list('?limit=4');
    expect(keys(first)).toEqual(['B-7', 'B-3', 'B-11', 'B-14']);
    expect(first.next_cursor).toBeTruthy();
    const second = await list(`?limit=4&cursor=${first.next_cursor ?? ''}`);
    expect(keys(second)).toEqual(['B-12', 'B-9']);
    expect(second.next_cursor).toBeNull();
  });

  it('refuses an unknown filter, sort or query parameter and a bad limit', async () => {
    for (const query of ['?filter=nope', '?sort=nope', '?nope=1', '?limit=0', '?limit=201']) {
      const response = await request(`boards${query}`);
      expect(response.status, query).toBe(422);
      expect((await json<Problem>(response)).code).toBe('invalid_query');
    }
  });

  it('hides restricted boards from people who are not on them', async () => {
    expect(keys(await list())).not.toContain('B-16');
    asTom();
    const page = await list();
    expect(keys(page)).toContain('B-9');
    expect(keys(page)).not.toContain('B-16');
    expect(page.items.find((b) => b.key === 'B-9')?.my_role).toBe('owner');
    expect(page.items.find((b) => b.key === 'B-3')?.my_role).toBe('editor');
    expect(page.items.find((b) => b.key === 'B-7')?.starred).toBe(false);
  });

  it('shows a member the restricted board with their role', async () => {
    const page = await list();
    expect(page.items.find((b) => b.key === 'B-9')?.my_role).toBe('editor');
  });

  it('shows a guest only the boards they are on', async () => {
    startMockSession(gwen);
    expect(keys(await list())).toEqual([]);
    expect((await request('boards/B-3')).status).toBe(404);
  });

  it('answers 401 without a session', async () => {
    endMockSession();
    expect((await request('boards')).status).toBe(401);
  });
});

describe('templates', () => {
  it('lists the built-in templates, Blank first, then the company templates', async () => {
    const { items } = await get<{ items: TemplateDto[] }>('board-templates');
    expect(items.map((t) => t.id)).toEqual([
      'blank',
      'retro',
      'kanban',
      'storymap',
      'flow',
      'brainstorm',
      'swot',
      'journey',
      'prioritisation',
      'sprint',
      'B-20',
    ]);
    expect(items.map((t) => t.title).slice(0, 10)).toEqual([
      'Blank board',
      'Retrospective',
      'Kanban',
      'User story map',
      'Flowchart',
      'Brainstorm',
      'SWOT analysis',
      'Customer journey map',
      '2x2 prioritisation',
      'Sprint planning',
    ]);
    expect(items[0]?.preview).toBeNull();
    expect(items[1]?.preview?.shapes[0]?.t).toBe('frame');
    expect(items.at(-1)).toMatchObject({
      kind: 'company',
      category: 'Company',
      ref: 'B-20',
      editable: true,
    });
    expect(items.every((t) => t.kind === 'company' || !t.editable)).toBe(true);
  });
});

describe('create', () => {
  it('creates a blank board owned by the caller, 201 with Location and ETag', async () => {
    const response = await post('boards', { title: '  Roadmap  ' });
    expect(response.status).toBe(201);
    expect(response.headers.get('Location')).toBe('/api/v1/boards/B-21');
    expect(response.headers.get('ETag')).toBe('"1"');
    const board = await json<BoardDto>(response);
    expect(board).toMatchObject({
      key: 'B-21',
      title: 'Roadmap',
      owner_id: maya,
      visibility: 'org',
      org_role: 'editor',
      my_role: 'owner',
      item_count: 0,
      source: null,
    });
  });

  it('names an untitled board "Untitled board"', async () => {
    const board = await json<BoardDto>(await post('boards', {}));
    expect(board.title).toBe('Untitled board');
  });

  it('creates from a built-in template, keeping its title and recording the source', async () => {
    const board = await json<BoardDto>(await post('boards', { template: 'retro' }));
    expect(board).toMatchObject({
      title: 'Retrospective',
      source: { kind: 'template', ref: 'retro' },
    });
    expect(board.item_count).toBeGreaterThan(0);
  });

  it('creates from a company template board', async () => {
    const board = await json<BoardDto>(
      await post('boards', { title: 'Interviews', template: 'B-20' }),
    );
    expect(board).toMatchObject({ title: 'Interviews', source: { kind: 'template', ref: 'B-20' } });
  });

  it('puts the new board in the list at once, ahead of boards never opened', async () => {
    const created = await json<BoardDto>(await post('boards', {}));
    expect(keys(await list('?filter=mine'))).toContain(created.key);
  });

  it('refuses an unknown template, a bad title, an owner org role and unknown fields', async () => {
    const unknown = await post('boards', { template: 'nope' });
    expect(unknown.status).toBe(422);
    expect((await json<Problem>(unknown)).errors?.[0]?.pointer).toBe('/template');
    expect((await post('boards', { title: '   ' })).status).toBe(422);
    expect((await post('boards', { title: 'x'.repeat(256) })).status).toBe(422);
    expect((await post('boards', { org_role: 'owner' })).status).toBe(422);
    expect((await post('boards', { nope: 1 })).status).toBe(422);
  });

  it('replays the first answer for a repeated Idempotency-Key', async () => {
    const headers = { 'Idempotency-Key': 'same-key' };
    const again = () => request('boards', 'POST', { title: 'Once' }, headers);
    const first = await json<BoardDto>(await again());
    const second = await json<BoardDto>(await again());
    expect(second.key).toBe(first.key);
    expect(mockBoards.boards.size).toBe(11);
  });

  it('refuses guests', async () => {
    startMockSession(gwen);
    expect((await post('boards', {})).status).toBe(403);
  });
});

describe('one board and patch', () => {
  it('reads a board with its ETag, by key or by id', async () => {
    const response = await request('boards/B-7');
    expect(response.headers.get('ETag')).toBe('"1"');
    const board = await json<BoardDto>(response);
    expect(board.title).toBe('Sprint 41 retro');
    expect((await request('boards/b-7')).status).toBe(200);
    expect((await request('boards/B-999')).status).toBe(404);
  });

  it('merge-patches the title and description, bumping the version', async () => {
    const response = await patch('boards/B-7', { title: 'Sprint 42 retro', description: 'New' });
    expect(response.status).toBe(200);
    expect(response.headers.get('ETag')).toBe('"2"');
    expect(await json<BoardDto>(response)).toMatchObject({
      title: 'Sprint 42 retro',
      description: 'New',
      version: 2,
    });
  });

  it('refuses a stale If-Match with 412 and the current board', async () => {
    await patch('boards/B-7', { title: 'A' });
    const response = await patch('boards/B-7', { title: 'B' }, { 'If-Match': '"1"' });
    expect(response.status).toBe(412);
    expect((await json<Problem>(response)).code).toBe('version_conflict');
    const fresh = await patch('boards/B-7', { title: 'C' }, { 'If-Match': '"2"' });
    expect(fresh.status).toBe(200);
  });

  it('changes sharing for the owner only and edits for editors', async () => {
    const sharing = await patch('boards/B-7', { visibility: 'restricted', org_role: 'viewer' });
    expect(sharing.status).toBe(200);
    asTom();
    // Tom is an editor of B-3: he can retitle it but not change who sees it.
    expect((await patch('boards/B-3', { title: 'Q4 plan' })).status).toBe(200);
    expect((await patch('boards/B-3', { visibility: 'restricted' })).status).toBe(403);
    expect((await patch('boards/B-3', { nope: 1 })).status).toBe(422);
  });

  it('refuses to retitle a board the caller can only read', async () => {
    required(mockBoards.boards.get('B-3')).orgRole = 'viewer';
    asTom();
    expect((await patch('boards/B-3', { title: 'x' })).status).toBe(403);
  });

  it('refuses an empty or too long title', async () => {
    expect((await patch('boards/B-7', { title: '' })).status).toBe(422);
    expect((await patch('boards/B-7', { title: 'x'.repeat(256) })).status).toBe(422);
  });
});

describe('star, opened and lifecycle', () => {
  it('stars and unstars for the caller only', async () => {
    expect((await post('boards/B-3:star')).status).toBe(204);
    expect(keys(await list('?filter=starred'))).toContain('B-3');
    asTom();
    expect(keys(await list('?filter=starred'))).toEqual([]);
    startMockSession(maya);
    expect((await post('boards/B-3:unstar')).status).toBe(204);
    expect(keys(await list('?filter=starred'))).not.toContain('B-3');
  });

  it('saves a board as a company template, only for its owner', async () => {
    const res = await post('boards/B-3:saveAsTemplate', {
      title: 'Retro kit',
      category: 'Retrospectives',
    });
    expect(res.status).toBe(201);
    const template = await json<{ is_template: boolean; title: string; key: string }>(res);
    expect(template).toMatchObject({ is_template: true, title: 'Retro kit' });
    expect(keys(await list('?filter=templates'))).toContain(template.key);
    asTom();
    expect((await post('boards/B-3:saveAsTemplate', {})).status).toBe(403);
  });

  it('records when the caller opened a board and sorts by it', async () => {
    expect((await post('boards/B-12:opened')).status).toBe(204);
    const page = await list();
    expect(keys(page)[0]).toBe('B-12');
    expect(page.items[0]?.last_opened_at).toBeTruthy();
  });

  it('archives and unarchives a board of the owner', async () => {
    const archived = await json<BoardDto>(await post('boards/B-3:archive'));
    expect(archived.archived_at).toBeTruthy();
    expect(keys(await list())).not.toContain('B-3');
    expect(keys(await list('?filter=archived'))).toContain('B-3');
    await post('boards/B-3:unarchive');
    expect(keys(await list())).toContain('B-3');
  });

  it('trashes with DELETE and restores with :restore, for owners and editors', async () => {
    asTom();
    expect((await del('boards/B-3')).status).toBe(403);
    startMockSession(maya);
    expect((await del('boards/B-3')).status).toBe(204);
    expect(keys(await list())).not.toContain('B-3');
    expect(keys(await list('?filter=trash'))).toContain('B-3');
    const restored = await json<BoardDto>(await post('boards/B-3:restore'));
    expect(restored.deleted_at).toBeNull();
    expect(keys(await list())).toContain('B-3');
  });

  it('duplicates a board into a new one owned by the caller', async () => {
    asTom();
    const response = await post('boards/B-3:duplicate', {});
    expect(response.status).toBe(201);
    const copy = await json<BoardDto>(response);
    expect(copy).toMatchObject({
      title: 'Copy of Q4 planning',
      owner_id: tom,
      source: { kind: 'copy', ref: 'B-3' },
      item_count: 74,
    });
    const named = await json<BoardDto>(await post('boards/B-3:duplicate', { title: 'Plan B' }));
    expect(named.title).toBe('Plan B');
  });
});

describe('members', () => {
  it('lists the owner first, then the members', async () => {
    const { items } = await get<{ items: MemberDto[] }>('boards/B-9/members');
    expect(items).toEqual([
      expect.objectContaining({ principal: tom, role: 'owner' }),
      expect.objectContaining({ principal: maya, role: 'editor' }),
    ]);
  });

  it('adds, re-roles and removes a member, for owners and editors', async () => {
    const ines = MOCK_USERS[3]?.user.id ?? '';
    const added = await post('boards/B-7/members', { principal: ines, role: 'viewer' });
    expect(added.status).toBe(201);
    const duplicate = await post('boards/B-7/members', { principal: ines, role: 'editor' });
    expect(duplicate.status).toBe(409);
    const reroled = await patch(`boards/B-7/members/${ines}`, { role: 'editor' });
    const changed = await json<MemberDto>(reroled);
    expect(changed.role).toBe('editor');
    expect((await get<{ items: MemberDto[] }>('boards/B-7/members')).items).toHaveLength(2);
    expect((await del(`boards/B-7/members/${ines}`)).status).toBe(204);
    expect((await get<{ items: MemberDto[] }>('boards/B-7/members')).items).toHaveLength(1);
    asTom();
    const refused = await post('boards/B-3/members', { principal: ines, role: 'viewer' });
    expect(refused.status).toBe(403);
  });

  it('refuses an unknown person, an owner role and a missing body', async () => {
    const unknown = await post('boards/B-7/members', { principal: 'nobody', role: 'viewer' });
    expect(unknown.status).toBe(422);
    const ines = MOCK_USERS[3]?.user.id ?? '';
    const owner = await post('boards/B-7/members', { principal: ines, role: 'owner' });
    expect(owner.status).toBe(422);
    expect((await post('boards/B-7/members')).status).toBe(422);
  });
});

describe('write failures and the log', () => {
  it('logs every write with its headers and answers an injected failure', async () => {
    mockBoards.failWrites = { status: 503, times: 1, detail: 'Try later' };
    const failed = await post('boards', { title: 'x' });
    expect(failed.status).toBe(503);
    const ok = await post('boards', { title: 'y' });
    expect(ok.status).toBe(201);
    expect(mockBoards.writes.map((w) => `${w.method} ${w.path}`)).toEqual([
      'POST /api/v1/boards',
      'POST /api/v1/boards',
    ]);
    expect(mockBoards.writes[0]?.idempotencyKey).toMatch(/^k-/);
  });
});

describe('frame templates (BD7c2)', () => {
  it('saves a frame as a frame template that stays out of the board picker, for owners and editors', async () => {
    const res = await post('boards/B-3:saveFrameAsTemplate', {
      frame_id: 'bd0000000002',
      title: 'Retro column',
      category: 'Retrospectives',
    });
    expect(res.status).toBe(201);
    const template = await json<{ key: string; title: string }>(res);
    expect(template.title).toBe('Retro column');

    const frames = await get<{ items: (TemplateDto & { shape: string })[] }>(
      'board-templates?kind=frame',
    );
    expect(frames.items.map((t) => t.title)).toEqual(['Retro column']);
    expect(frames.items[0]).toMatchObject({
      kind: 'company',
      shape: 'frame',
      category: 'Retrospectives',
      ref: template.key,
    });

    // The default kind is `board`: built-ins and board templates, never a frame template.
    const picker = await get<{ items: TemplateDto[] }>('board-templates');
    expect(picker.items.map((t) => t.title)).not.toContain('Retro column');
    expect(picker.items.every((t) => (t as { shape?: string }).shape === 'board')).toBe(true);

    // An editor who is not the owner may save a frame too.
    asTom();
    expect(
      (await post('boards/B-3:saveFrameAsTemplate', { frame_id: 'bd0000000002' })).status,
    ).toBe(201);

    // A viewer or a commenter may not.
    for (const role of ['viewer', 'commenter'] as const) {
      required(mockBoards.boards.get('B-3')).orgRole = role;
      expect(
        (await post('boards/B-3:saveFrameAsTemplate', { frame_id: 'bd0000000002' })).status,
      ).toBe(403);
    }
  });

  it('refuses a missing frame, an unknown field and an unknown kind', async () => {
    expect((await post('boards/B-3:saveFrameAsTemplate', {})).status).toBe(422);
    expect(
      (await post('boards/B-3:saveFrameAsTemplate', { frame_id: 'x', color: 'red' })).status,
    ).toBe(422);
    expect((await request('board-templates?kind=bogus')).status).toBe(422);
  });

  it('serves the portable JSON of a frame template to a member, and 404 otherwise', async () => {
    const saved = await json<{ key: string }>(
      await post('boards/B-3:saveFrameAsTemplate', { frame_id: 'bd0000000002', title: 'Lane' }),
    );
    const document = await get<{
      format: string;
      items: { t: string; d: { title?: string } }[];
    }>(`board-templates/${saved.key}/items`);
    expect(document.format).toBe('harness-board');
    expect(document.items.map((i) => i.t)).toEqual(['frame', 'sticky', 'sticky']);
    expect(document.items[0]?.d.title).toBe('Lane');

    asTom();
    expect((await request(`board-templates/${saved.key}/items`)).status).toBe(200);
    // A board that is not a template and a built-in id are not templates to read.
    expect((await request('board-templates/B-3/items')).status).toBe(404);
    expect((await request('board-templates/retro/items')).status).toBe(404);
  });
});
