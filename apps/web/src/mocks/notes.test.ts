import { afterEach, describe, expect, it } from 'vitest';
import { MOCK_USERS } from './fixtures';
import { mockNotes, rankBetween, resetMockNotes, TRASH_DAYS } from './notes';
import { endMockSession, startMockSession } from './state';
import { maya, mockServer, request, tom } from './test-helpers';

/** The shapes the tests read; the mocks may not import a module's types. */
interface NoteDto {
  key: string;
  title: string;
  icon: string | null;
  parent: string | null;
  version: number;
  deleted_at: string | null;
  doc_version: number;
  space: { id: string; name: string; kind: string };
  breadcrumbs: { key: string; title: string }[];
  attached: { ref: string; title: string | null }[];
  updated_at: string;
  owner_id: string;
}
interface SpaceDto {
  id: string;
  name: string;
  kind: string;
  my_role: string | null;
  owner_id: string | null;
  ref: string;
}
interface TreeDto {
  items: {
    id: string;
    key: string;
    title: string;
    icon: string | null;
    parent: string | null;
    rank: string;
    child_count: number;
  }[];
}
interface Problem {
  code: string;
  status: number;
  detail?: string;
}

mockServer(resetMockNotes);
afterEach(() => {
  endMockSession();
});

const json = async <T>(response: Response): Promise<T> => (await response.json()) as T;
const get = async <T>(path: string): Promise<T> => json<T>(await request(path));
const asTom = (): void => {
  startMockSession(tom);
};
const idOf = (name: string, spaces: SpaceDto[]): string =>
  spaces.find((s) => s.name === name)?.id ?? '';
const spaceId = async (name: string): Promise<string> =>
  idOf(name, (await get<{ items: SpaceDto[] }>('notes/spaces')).items);
const treeKeys = async (name: string): Promise<string[]> =>
  (await get<TreeDto>(`notes/spaces/${await spaceId(name)}/tree`)).items.map((i) => i.key);
let counter = 0;
const key = (): Record<string, string> => ({ 'Idempotency-Key': `k-${String((counter += 1))}` });

describe('mock mode shows Notes (WK2b D2)', () => {
  it('turns notes.enabled on in the bootstrap and lists the module', async () => {
    const bootstrap = await get<{ features: string[]; modules: string[] }>('bootstrap');
    expect(bootstrap.features).toContain('notes.enabled');
    expect(bootstrap.modules).toContain('notes');
  });
});

describe('spaces (WK2b D2, D15)', () => {
  it('lists the workspace spaces, then restricted, with the private space of the user last', async () => {
    const { items } = await get<{ items: SpaceDto[] }>('notes/spaces');
    expect(items.map((s) => [s.name, s.kind, s.my_role])).toEqual([
      ['Product', 'workspace', 'admin'],
      ['Engineering', 'workspace', 'admin'],
      ['Growth', 'workspace', 'editor'],
      ['Customers', 'workspace', 'viewer'],
      ['Leadership', 'restricted', 'admin'],
      ['Private', 'private', 'admin'],
    ]);
    expect(items.at(-1)?.owner_id).toBe(maya);
    expect(items[0]?.ref).toMatch(/^notes_space:/);
  });

  it('shows another user their own private space and hides restricted spaces they are not in', async () => {
    asTom();
    const { items } = await get<{ items: SpaceDto[] }>('notes/spaces');
    expect(items.map((s) => s.name)).toEqual([
      'Product',
      'Engineering',
      'Growth',
      'Customers',
      'Private',
    ]);
    expect(items.at(-1)?.owner_id).toBe(tom);
    expect(items.find((s) => s.name === 'Product')?.my_role).toBe('editor');
  });

  it('creates spaces by the rules: admins workspace, members restricted, never private', async () => {
    const created = await request(
      'notes/spaces',
      'POST',
      { name: 'Research', kind: 'workspace' },
      key(),
    );
    expect(created.status).toBe(201);
    expect((await json<SpaceDto>(created)).my_role).toBe('editor');
    expect(
      (await request('notes/spaces', 'POST', { name: 'Hidden', kind: 'private' })).status,
    ).toBe(422);
    expect((await request('notes/spaces', 'POST', { name: '', kind: 'restricted' })).status).toBe(
      422,
    );
    asTom();
    expect((await request('notes/spaces', 'POST', { name: 'Ops', kind: 'workspace' })).status).toBe(
      403,
    );
    const restricted = await json<SpaceDto>(
      await request('notes/spaces', 'POST', { name: 'Tom only', kind: 'restricted' }),
    );
    expect(restricted.my_role).toBe('admin');
    startMockSession(maya);
    const names = (await get<{ items: SpaceDto[] }>('notes/spaces')).items.map((s) => s.name);
    expect(names).toContain('Research');
    expect(names).not.toContain('Tom only');
  });

  it('patches a space for its admin only', async () => {
    const id = await spaceId('Product');
    const ok = await request(`notes/spaces/${id}`, 'PATCH', { name: 'Product team' });
    expect((await json<SpaceDto>(ok)).name).toBe('Product team');
    asTom();
    expect((await request(`notes/spaces/${id}`, 'PATCH', { name: 'Mine now' })).status).toBe(403);
  });

  it('lists the members of a visible space and hides an invisible one', async () => {
    const id = await spaceId('Leadership');
    const members = await get<{ items: { user_id: string; role: string }[] }>(
      `notes/spaces/${id}/members`,
    );
    expect(members.items).toEqual([expect.objectContaining({ user_id: maya, role: 'admin' })]);
    asTom();
    expect((await request(`notes/spaces/${id}/members`)).status).toBe(404);
    expect((await request(`notes/spaces/${id}/tree`)).status).toBe(404);
  });
});

describe('tree and pages', () => {
  it('returns the live pages of a space depth first in rank order with child counts', async () => {
    const { items } = await get<TreeDto>(`notes/spaces/${await spaceId('Product')}/tree`);
    expect(items.map((i) => i.key)).toEqual(['N-1', 'N-2', 'N-3', 'N-4', 'N-5', 'N-6']);
    expect(items[1]).toMatchObject({ key: 'N-2', title: 'Roadmap', parent: 'N-1', child_count: 2 });
    expect(items[0]).toEqual({
      id: expect.any(String) as string,
      key: 'N-1',
      title: 'Product handbook',
      icon: '📘',
      parent: null,
      rank: expect.any(String) as string,
      child_count: 2,
      shared: false,
      role: 'admin',
    });
  });

  it('reads a page with breadcrumbs, attached refs and an ETag', async () => {
    const response = await request('notes/N-4');
    expect(response.headers.get('ETag')).toBe('"1"');
    const note = await json<NoteDto>(response);
    expect(note).toMatchObject({
      key: 'N-4',
      title: 'Pricing page copy',
      parent: 'N-2',
      deleted_at: null,
      space: { name: 'Product', kind: 'workspace' },
      breadcrumbs: [
        { key: 'N-1', title: 'Product handbook' },
        { key: 'N-2', title: 'Roadmap' },
      ],
      attached: [{ ref: 'T-1', title: 'Prepare the product demo' }],
      owner_id: maya,
    });
    expect(await json<NoteDto>(await request('notes/n-4'))).toMatchObject({ key: 'N-4' });
  });

  it('answers 404 for an unknown page and for a page in a space the user cannot see', async () => {
    expect((await request('notes/N-999')).status).toBe(404);
    asTom();
    expect((await request('notes/N-12')).status).toBe(404);
    expect((await request('notes/N-13')).status).toBe(404);
  });

  it('answers 401 without a session', async () => {
    endMockSession();
    expect((await request('notes/spaces')).status).toBe(401);
  });

  it('lists recently updated pages newest first, with a limit and a cursor', async () => {
    const first = await get<{ items: NoteDto[]; next_cursor: string | null }>('notes?limit=3');
    expect(first.items.map((n) => n.key)).toEqual(['N-13', 'N-4', 'N-7']);
    expect(first.next_cursor).not.toBeNull();
    // The server's `NoteSummary`: the page without its space name, breadcrumbs and properties.
    expect(Object.keys(first.items[0] ?? {}).sort()).toEqual(
      [
        'created_at',
        'created_by_agent',
        'icon',
        'id',
        'key',
        'owner_id',
        'parent',
        'ref',
        'space_id',
        'title',
        'updated_at',
        'version',
      ].sort(),
    );
    const next = await get<{ items: NoteDto[] }>(`notes?limit=3&cursor=${first.next_cursor ?? ''}`);
    expect(next.items.map((n) => n.key)).toEqual(['N-10', 'N-6', 'N-5']);
    expect((await request('notes?limit=0')).status).toBe(422);
  });

  it('searches titles with q and with POST /notes:query', async () => {
    expect((await get<{ items: NoteDto[] }>('notes?q=pricing')).items.map((n) => n.key)).toEqual([
      'N-4',
    ]);
    const body = await json<{ items: NoteDto[] }>(
      await request('notes:query', 'POST', { q: 'runbook' }),
    );
    expect(body.items.map((n) => n.key)).toEqual(['N-9']);
  });
});

describe('create', () => {
  it('creates a page last among its siblings with the next key, and replays an Idempotency-Key', async () => {
    const space_id = await spaceId('Product');
    const headers = { 'Idempotency-Key': 'create-1' };
    const first = await request(
      'notes',
      'POST',
      { space_id, title: 'Untitled', parent: 'N-2' },
      headers,
    );
    expect(first.status).toBe(201);
    const note = await json<NoteDto>(first);
    expect(note).toMatchObject({ key: 'N-14', title: 'Untitled', parent: 'N-2', owner_id: maya });
    const again = await json<NoteDto>(
      await request('notes', 'POST', { space_id, title: 'Untitled', parent: 'N-2' }, headers),
    );
    expect(again.key).toBe('N-14');
    expect(mockNotes.notes.size).toBe(14);
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-2', 'N-3', 'N-4', 'N-14', 'N-5', 'N-6']);
  });

  it('attaches the new page to the refs of attach_to and checks the input', async () => {
    const space_id = await spaceId('Product');
    const note = await json<NoteDto>(
      await request('notes', 'POST', { space_id, attach_to: ['t-1'] }, key()),
    );
    expect(note.attached.map((a) => a.ref)).toEqual(['T-1']);
    expect(note.title).toBe('Untitled');
    const bad = [
      { space_id, title: '' },
      { space_id, title: 'x'.repeat(256) },
      { space_id, attach_to: ['nope'] },
      { space_id, parent: 'N-8' },
    ];
    for (const body of bad) expect((await request('notes', 'POST', body, key())).status).toBe(422);
    expect((await request('notes', 'POST', { space_id: 'missing' }, key())).status).toBe(404);
  });

  it('refuses a viewer', async () => {
    const response = await request(
      'notes',
      'POST',
      { space_id: await spaceId('Customers') },
      key(),
    );
    expect(response.status).toBe(403);
    expect((await json<Problem>(response)).code).toBe('forbidden');
  });

  it('places a page before or after a sibling', async () => {
    const space_id = await spaceId('Product');
    await request('notes', 'POST', { space_id, parent: 'N-2', before: 'N-3' }, key());
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-2', 'N-14', 'N-3', 'N-4', 'N-5', 'N-6']);
  });
});

describe('rename, icon, agent policy', () => {
  it('patches the title and icon as merge-patch and bumps the version', async () => {
    const response = await request(
      'notes/N-4',
      'PATCH',
      { title: 'Pricing copy v2', icon: '✍️' },
      key(),
    );
    const note = await json<NoteDto>(response);
    expect(note).toMatchObject({ title: 'Pricing copy v2', icon: '✍️', version: 2 });
    const cleared = await json<NoteDto>(await request('notes/N-4', 'PATCH', { icon: null }, key()));
    expect(cleared).toMatchObject({ icon: null, title: 'Pricing copy v2', version: 3 });
  });

  it('checks the title length and that an icon is one grapheme', async () => {
    expect((await request('notes/N-4', 'PATCH', { title: '' })).status).toBe(422);
    expect((await request('notes/N-4', 'PATCH', { title: 'y'.repeat(256) })).status).toBe(422);
    expect((await request('notes/N-4', 'PATCH', { icon: 'ab' })).status).toBe(422);
    expect((await request('notes/N-4', 'PATCH', { icon: '' })).status).toBe(422);
    expect((await request('notes/N-4', 'PATCH', { icon: '👩🏽‍💻' })).status).toBe(200);
  });

  it('honours If-Match when it is sent and ignores its absence', async () => {
    const stale = await request('notes/N-4', 'PATCH', { title: 'A' }, { 'If-Match': '"9"' });
    expect(stale.status).toBe(412);
    expect((await request('notes/N-4', 'PATCH', { title: 'A' })).status).toBe(200);
  });

  it('refuses a viewer with 403', async () => {
    const response = await request('notes/N-11', 'PATCH', { title: 'Mine' });
    expect(response.status).toBe(403);
  });

  it("sets a page's agent policy only for the owner or a space admin (WK2a), else 403", async () => {
    const owner = mockNotes.notes.get('N-4')?.ownerId;
    expect(owner).not.toBe(tom);
    asTom();
    // Tom edits in Product but neither owns N-4 nor administers the space.
    const refused = await request('notes/N-4', 'PATCH', { agent_policy: 'review' }, key());
    expect(refused.status).toBe(403);
    expect((await json<Problem>(refused)).code).toBe('forbidden');
    expect((await request('notes/N-4', 'PATCH', { title: 'Tom renames' }, key())).status).toBe(200);
    const mine = await json<NoteDto>(
      await request(
        'notes',
        'POST',
        { space_id: await spaceId('Product'), title: 'Tom page' },
        key(),
      ),
    );
    const own = await request(`notes/${mine.key}`, 'PATCH', { agent_policy: 'review' }, key());
    expect(own.status).toBe(200);
    // The space admin (Maya) may set it on any page.
    startMockSession(maya);
    expect((await request('notes/N-4', 'PATCH', { agent_policy: 'review' }, key())).status).toBe(
      200,
    );
  });

  it('answers unknown members and a null title with 400 like the server', async () => {
    const unknown = await request('notes/N-4', 'PATCH', { colour: 'red' }, key());
    expect(unknown.status).toBe(400);
    expect((await json<Problem>(unknown)).code).toBe('malformed_request');
    expect((await request('notes/N-4', 'PATCH', { title: null }, key())).status).toBe(400);
  });
});

describe('move', () => {
  it('moves within a space, last among the new siblings', async () => {
    const note = await json<NoteDto>(
      await request('notes/N-5:move', 'POST', { parent: 'N-2' }, key()),
    );
    expect(note).toMatchObject({ key: 'N-5', parent: 'N-2' });
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-2', 'N-3', 'N-4', 'N-5', 'N-6']);
    expect(
      (await get<TreeDto>(`notes/spaces/${await spaceId('Product')}/tree`)).items[1]?.child_count,
    ).toBe(3);
  });

  it('refuses a cycle with 422', async () => {
    const under = await request('notes/N-1:move', 'POST', { parent: 'N-3' }, key());
    expect(under.status).toBe(422);
    expect((await json<Problem>(under)).detail).toMatch(/itself or its descendants/);
    expect((await request('notes/N-1:move', 'POST', { parent: 'N-1' }, key())).status).toBe(422);
  });

  it('moves up and down with before and after', async () => {
    await request('notes/N-4:move', 'POST', { before: 'N-3' }, key());
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-2', 'N-4', 'N-3', 'N-5', 'N-6']);
    await request('notes/N-4:move', 'POST', { after: 'N-3' }, key());
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-2', 'N-3', 'N-4', 'N-5', 'N-6']);
    expect((await request('notes/N-4:move', 'POST', { before: 'N-9' }, key())).status).toBe(422);
  });

  it('moves between workspace spaces without a confirmation, taking the subtree along', async () => {
    const space_id = await spaceId('Engineering');
    const note = await json<NoteDto>(await request('notes/N-2:move', 'POST', { space_id }, key()));
    expect(note).toMatchObject({ key: 'N-2', parent: null, space: { name: 'Engineering' } });
    expect(await treeKeys('Engineering')).toEqual(['N-8', 'N-9', 'N-2', 'N-3', 'N-4']);
    expect((await json<NoteDto>(await request('notes/N-4'))).space.name).toBe('Engineering');
  });

  it('answers 409 naming both space kinds until the visibility change is confirmed', async () => {
    const space_id = await spaceId('Private');
    const refused = await request('notes/N-2:move', 'POST', { space_id }, key());
    expect(refused.status).toBe(409);
    const problem = await json<Problem>(refused);
    expect(problem.code).toBe('conflict');
    expect(problem.detail).toMatch(/workspace space Product.*private space Private/);
    expect(problem.detail).toMatch(/3 pages/);
    expect((await json<NoteDto>(await request('notes/N-2'))).space.name).toBe('Product');
    const done = await request(
      'notes/N-2:move',
      'POST',
      { space_id, confirm_visibility_change: true },
      key(),
    );
    expect(done.status).toBe(200);
    expect((await json<NoteDto>(await request('notes/N-3'))).space.kind).toBe('private');
  });

  it('refuses a viewer and a move into a space the user cannot write to', async () => {
    expect((await request('notes/N-11:move', 'POST', { parent: null }, key())).status).toBe(403);
    const target = await spaceId('Customers');
    expect((await request('notes/N-2:move', 'POST', { space_id: target }, key())).status).toBe(403);
  });
});

describe('trash and restore', () => {
  it('trashes the page with its subtree, lists the batch root and restores the batch', async () => {
    expect((await request('notes/N-2', 'DELETE', undefined, key())).status).toBe(204);
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-5', 'N-6']);
    // The server's `TrashedNote`: the batch root with the size of the batch, not a `Note`.
    const trash = await get<{ items: Record<string, unknown>[] }>('notes/trash');
    expect(trash.items.map((n) => n['key'])).toEqual(['N-2']);
    expect(Object.keys(trash.items[0] ?? {}).sort()).toEqual(
      ['deleted_at', 'deleted_by', 'icon', 'id', 'key', 'pages', 'space_id', 'title'].sort(),
    );
    expect(trash.items[0]?.['pages']).toBe(3);
    expect(typeof trash.items[0]?.['deleted_at']).toBe('string');
    // `GET /notes/{key}` reads live pages only: a trashed page is a 404, as on the server.
    expect((await request('notes/N-4')).status).toBe(404);
    expect((await request('notes/N-2')).status).toBe(404);
    const restored = await request('notes/N-2:restore', 'POST', undefined, key());
    expect(restored.status).toBe(200);
    expect((await json<NoteDto>(restored)).deleted_at).toBeNull();
    // It was the first child, so it comes back last among its siblings (WK2a D4).
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-5', 'N-2', 'N-3', 'N-4', 'N-6']);
    expect((await get<{ items: NoteDto[] }>('notes/trash')).items).toEqual([]);
  });

  it('restores a page after its former previous sibling', async () => {
    await request('notes/N-5', 'DELETE', undefined, key());
    await request('notes/N-5:restore', 'POST', undefined, key());
    expect(await treeKeys('Product')).toEqual(['N-1', 'N-2', 'N-3', 'N-4', 'N-5', 'N-6']);
  });

  it('puts a restored root at the top level when its parent is gone, and last otherwise', async () => {
    await request('notes/N-4', 'DELETE', undefined, key());
    await request('notes/N-2', 'DELETE', undefined, key());
    const restored = await json<NoteDto>(
      await request('notes/N-4:restore', 'POST', undefined, key()),
    );
    expect(restored.parent).toBeNull();
    expect((await treeKeys('Product')).at(-1)).toBe('N-4');
  });

  it('keeps pages 30 days, then they are gone', async () => {
    await request('notes/N-6', 'DELETE', undefined, key());
    const note = mockNotes.notes.get('N-6');
    if (!note) throw new Error('missing fixture');
    note.deletedAt = new Date(Date.now() - (TRASH_DAYS - 1) * 86_400_000).toISOString();
    expect((await get<{ items: NoteDto[] }>('notes/trash')).items.map((n) => n.key)).toEqual([
      'N-6',
    ]);
    note.deletedAt = new Date(Date.now() - (TRASH_DAYS + 1) * 86_400_000).toISOString();
    expect((await get<{ items: NoteDto[] }>('notes/trash')).items).toEqual([]);
    expect((await request('notes/N-6')).status).toBe(404);
    expect((await request('notes/N-6:restore', 'POST', undefined, key())).status).toBe(404);
  });

  it('refuses to restore a live page, and a viewer to trash', async () => {
    expect((await request('notes/N-4:restore', 'POST', undefined, key())).status).toBe(409);
    expect((await request('notes/N-11', 'DELETE', undefined, key())).status).toBe(403);
  });
});

describe('attach and detach', () => {
  it('attaches and detaches a ref, and shows the page in the target backlinks', async () => {
    const attached = await json<NoteDto>(
      await request('notes/N-6:attach', 'POST', { target: 't-205' }, key()),
    );
    expect(attached.attached.map((a) => a.ref)).toEqual(['T-205']);
    const links = await get<{ groups: { items: { other: { ref: string } }[] }[] }>(
      'refs/T-205/links',
    );
    expect(links.groups.flatMap((g) => g.items.map((i) => i.other.ref))).toContain('N-6');
    const detached = await json<NoteDto>(
      await request('notes/N-6:detach', 'POST', { target: 'T-205' }, key()),
    );
    expect(detached.attached).toEqual([]);
    expect((await request('notes/N-6:attach', 'POST', { target: 'nope' }, key())).status).toBe(422);
  });
});

describe('content, export and edits', () => {
  it('serves the Markdown with its outline, and ProseMirror JSON on request', async () => {
    const md = await get<{
      body: string;
      outline: { level: number; text: string }[];
      format: string;
      truncated: boolean;
    }>('notes/N-4/content');
    expect(md.format).toBe('markdown');
    expect(md.truncated).toBe(false);
    expect(md.body).toContain('[[T-1]]');
    expect(md.body).toContain('@maya');
    expect(md.outline.map((o) => o.text)).toEqual([
      'Plans',
      'Open questions',
      'Plan comparison',
      'Next steps',
    ]);
    const pm = await get<{ body: { type: string }; format: string }>(
      'notes/N-4/content?format=prosemirror',
    );
    expect(pm).toMatchObject({ format: 'prosemirror', body: { type: 'doc' } });
    expect((await request('notes/N-4/content?format=prosemirror&cursor=x')).status).toBe(422);
    const section = await get<{ body: string }>('notes/N-4/content?section=Plans');
    expect(section.body).toMatch(/^## Plans/);
    expect(section.body).not.toContain('Open questions');
  });

  it('exports Markdown with a front matter', async () => {
    const response = await request('notes/N-4/export');
    expect(response.headers.get('Content-Type')).toMatch(/^text\/markdown/);
    const text = await response.text();
    expect(text).toMatch(
      /^---\nkey: N-4\ntitle: "Pricing page copy"\nspace: "Product"\nowner: "Maya Lind"\nattached: \[T-1\]/,
    );
    expect(text).toContain('## Plans');
  });

  it('applies the five edit operations and bumps the document version', async () => {
    const before = (await get<NoteDto>('notes/N-6')).doc_version;
    const ops = [
      { op: 'append', markdown: 'Added line.' },
      { op: 'str_replace', old: 'A short fictional page', new: 'A short invented page' },
      { op: 'insert', markdown: 'Inserted.' },
    ];
    const edit = await request('notes/N-6:edit', 'POST', { ops }, key());
    expect(await json<{ status: string; doc_version: number }>(edit)).toMatchObject({
      status: 'applied',
      doc_version: before + 1,
    });
    const md = (await get<{ body: string }>('notes/N-6/content')).body;
    expect(md).toContain('A short invented page');
    expect(md.trimEnd().endsWith('Inserted.')).toBe(true);
    await request(
      'notes/N-6:edit',
      'POST',
      { ops: [{ op: 'replace_all', markdown: '# New\n\nBody' }] },
      key(),
    );
    expect((await get<{ body: string }>('notes/N-6/content')).body).toBe('# New\n\nBody\n');
    await request(
      'notes/N-4:edit',
      'POST',
      { ops: [{ op: 'replace_section', heading: 'Plans', markdown: '## Plans\n\nOne plan.' }] },
      key(),
    );
    const replaced = (await get<{ body: string }>('notes/N-4/content')).body;
    expect(replaced).toContain('One plan.');
    expect(replaced).toContain('## Open questions');
    expect(replaced).not.toContain('**Starter**');
  });

  it('reports operations that cannot be applied, and refuses empty ops and a viewer', async () => {
    const bad = await request(
      'notes/N-6:edit',
      'POST',
      { ops: [{ op: 'str_replace', old: 'absent', new: 'x' }] },
      key(),
    );
    expect(bad.status).toBe(422);
    expect(
      (await json<{ errors: { pointer: string; code: string }[] }>(bad)).errors[0],
    ).toMatchObject({
      pointer: '/ops/0',
      code: 'not_found',
    });
    expect((await request('notes/N-6:edit', 'POST', { ops: [] }, key())).status).toBe(422);
    expect(
      (await request('notes/N-11:edit', 'POST', { ops: [{ op: 'append', markdown: 'x' }] }, key()))
        .status,
    ).toBe(403);
    const proposed = await json<{ status: string; proposal: string | null }>(
      await request(
        'notes/N-6:edit',
        'POST',
        { ops: [{ op: 'append', markdown: 'x' }], mode: 'propose' },
        key(),
      ),
    );
    expect(proposed.status).toBe('proposed');
  });

  it('lists the applied agent edit and reverts it once', async () => {
    const list = await get<{
      items: { id: string; source_ref: string; revertable: boolean; reverted_at: string | null }[];
    }>('notes/N-4/edits');
    // The direct edit, newest first, and the one that applied through proposal PC-13.
    expect(list.items).toHaveLength(2);
    expect(list.items[1]).toMatchObject({ source_ref: 'TH-2', proposal: 'PC-13' });
    expect(list.items[0]).toMatchObject({
      source_ref: 'TH-1',
      revertable: true,
      reverted_at: null,
    });
    // The server's `AgentEditRecord`: the user the agent acted for, no `actor` and no provider.
    expect(Object.keys(list.items[0] ?? {}).sort()).toEqual(
      [
        'created_at',
        'id',
        'on_behalf_of',
        'proposal',
        'revertable',
        'reverted_at',
        'source_ref',
        'summary',
      ].sort(),
    );
    const id = list.items[0]?.id ?? '';
    const reverted = await request(`notes/N-4/edits/${id}:revert`, 'POST', undefined, key());
    expect(await json<unknown>(reverted)).toEqual({ reverted: 1, conflicts: [] });
    expect(
      (await get<{ items: { reverted_at: string | null }[] }>('notes/N-4/edits')).items[0]
        ?.reverted_at,
    ).not.toBeNull();
    expect((await request(`notes/N-4/edits/${id}:revert`, 'POST', undefined, key())).status).toBe(
      409,
    );
    expect((await request('notes/N-4/edits/nope:revert', 'POST', undefined, key())).status).toBe(
      404,
    );
  });

  it('can answer a revert with conflicts', async () => {
    mockNotes.revertConflict = true;
    const id = mockNotes.edits[0]?.id ?? '';
    const result = await json<{
      reverted: number;
      conflicts: { block_id: string; markdown: string }[];
    }>(await request(`notes/N-4/edits/${id}:revert`, 'POST', undefined, key()));
    expect(result.reverted).toBe(0);
    expect(result.conflicts).toHaveLength(1);
    expect(mockNotes.edits[0]?.reverted_at).toBeNull();
  });
});

describe('refs, writes and toggles', () => {
  it('resolves N- refs for the peek from the same data', async () => {
    const resolved = await get<{ ref: string; title: string; module: string; state: string }>(
      'refs/N-4',
    );
    expect(resolved).toMatchObject({
      ref: 'N-4',
      title: 'Pricing page copy',
      module: 'notes',
      state: 'active',
    });
  });

  it('logs writes with their Idempotency-Key and no If-Match, and injects failures', async () => {
    await request('notes/N-4', 'PATCH', { title: 'Logged' }, { 'Idempotency-Key': 'log-1' });
    expect(mockNotes.writes.at(-1)).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/notes/N-4',
      idempotencyKey: 'log-1',
      ifMatch: null,
      body: { title: 'Logged' },
    });
    mockNotes.failWrites = { status: 503, times: 1 };
    expect((await request('notes/N-4', 'PATCH', { title: 'Again' }, key())).status).toBe(503);
    expect((await request('notes/N-4', 'PATCH', { title: 'Again' }, key())).status).toBe(200);
  });

  it('keeps one rank space: ranks sort between their neighbours', () => {
    const ranks: string[] = [];
    for (let i = 0; i < 40; i++) ranks.push(rankBetween(ranks.at(-1)));
    expect([...ranks].sort()).toEqual(ranks);
    expect(new Set(ranks).size).toBe(40);
    const mid = rankBetween('a', 'b');
    expect(mid > 'a' && mid < 'b').toBe(true);
    const lower = rankBetween(undefined, 'a');
    expect(lower < 'a').toBe(true);
    const tight = rankBetween('az', 'b');
    expect(tight > 'az' && tight < 'b').toBe(true);
  });

  it('knows Maya and Tom as the fixture people', () => {
    expect(MOCK_USERS[0]?.user.display_name).toBe('Maya Lind');
    expect(MOCK_USERS[1]?.user.display_name).toBe('Tom Becker');
  });
});
