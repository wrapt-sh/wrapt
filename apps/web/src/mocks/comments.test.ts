import type { Paths } from '@wrapt/api-client/client';
import { describe, expect, it } from 'vitest';
import { extractHandles, mockComments, resetMockComments, seedMockComments } from './comments';
import { mockInbox, resetMockInbox } from './inbox';
import { MOCK_USERS } from './fixtures';
import { startMockSession } from './state';
import { maya, tom, gwen, mockServer, request } from './test-helpers';

const ines = required(MOCK_USERS[3]).user.id;

type Page = Paths['/api/v1/comments']['get']['responses'][200]['content']['application/json'];
mockServer(() => {
  resetMockComments();
  resetMockInbox();
});
const list = async (query = 'subject=T-1'): Promise<Page> =>
  (await request(`comments?${query}`)).json() as Promise<Page>;
const create = (body: unknown, key?: string) =>
  request('comments', 'POST', body, key ? { 'Idempotency-Key': key } : {});

describe('Comments mocks @SHL-FR-30 @SHL-FR-32', () => {
  it('lists and creates comments on a Notes page (the subject resolves through the Notes mock)', async () => {
    const empty = await request('comments?subject=N-4');
    expect(empty.status).toBe(200);
    const created = await create({ subject: 'N-4', body_md: 'A comment on a page' });
    expect(created.status).toBe(201);
    const page = await list('subject=N-4');
    expect(page.items.map((c) => c.body_md)).toContain('A comment on a page');
    expect((await request('comments?subject=N-9999')).status).toBe(404);
  });

  it('seeds one-level replies and an agent and pages 2,200 comments without duplicates', async () => {
    const initial = await list();
    expect(initial.items.some((c) => c.parent_id != null)).toBe(true);
    expect(initial.items.some((c) => c.author_via != null)).toBe(true);
    seedMockComments('T-1', 2200);
    let cursor: string | null | undefined;
    const ids: string[] = [];
    let pages = 0;
    do {
      const p = await list(
        `subject=T-1&limit=200${cursor ? `&cursor=${encodeURIComponent(cursor)}` : ''}`,
      );
      ids.push(...p.items.map((i) => i.id));
      cursor = p.next_cursor;
      pages++;
    } while (cursor);
    expect(pages).toBe(11);
    expect(ids).toHaveLength(2200);
    expect(new Set(ids).size).toBe(2200);
    expect(
      mockComments.requests
        .filter((r) => r.method === 'GET')
        .every((r) => r.endedAt !== undefined && r.endedAt >= r.startedAt),
    ).toBe(true);
  });

  it.each([
    '',
    'subject=T-1&limit=0',
    'subject=T-1&limit=201',
    'subject=T-1&cursor=no',
    'subject=T-1&limit=1&limit=2',
    'subject=T-1&extra=1',
  ])('validates list query %s', async (query) => {
    expect((await request(`comments?${query}`)).status).toBe(422);
  });

  it('requires readable subjects for reads and writes', async () => {
    for (const subject of ['T-9999', 'T-12', 'unknown']) {
      expect((await request(`comments?subject=${subject}`)).status).toBe(404);
      expect((await create({ subject, body_md: 'Hi' })).status).toBe(404);
    }
    startMockSession(tom);
    expect((await request('comments?subject=C-41')).status).toBe(404);
    startMockSession(gwen);
    expect((await request('comments?subject=C-41')).status).toBe(404);
  });

  it('orders equal timestamps by id, keeps tombstones in keyset pages, and follows a merged subject', async () => {
    const comments = seedMockComments('T-1', 5);
    for (const comment of comments) comment.created_at = '2026-10-23T09:00:00Z';
    const first = await list('subject=T-1&limit=2');
    expect(first.items.map((c) => c.id)).toEqual(comments.slice(0, 2).map((c) => c.id));
    await request(`comments/${required(comments[0]).id}`, 'DELETE');
    const second = await list(
      `subject=T-1&limit=2&cursor=${encodeURIComponent(required(first.next_cursor))}`,
    );
    const third = await list(
      `subject=T-1&limit=2&cursor=${encodeURIComponent(required(second.next_cursor))}`,
    );
    expect([...first.items, ...second.items, ...third.items].map((c) => c.id)).toEqual(
      comments.map((c) => c.id),
    );
    expect((await list()).items[0]?.body_md).toBe('');
    expect((await create({ subject: 'C-912', body_md: 'On the survivor' })).status).toBe(201);
    expect((await list('subject=C-7')).items[0]?.subject_ref).toBe('C-7');
  });

  it('replays create once, rejects mismatched bodies, and does not duplicate mention delivery', async () => {
    const body = { subject: 'T-1', body_md: 'Hello @tom and @TOM.' };
    const response = await create(body, 'comment-key');
    expect(response.status).toBe(201);
    expect(response.headers.get('ETag')).toBe('"1"');
    const first: unknown = await response.json();
    expect(await (await create(body, 'comment-key')).json()).toEqual(first);
    const mentions = [...(mockInbox.items.get(tom)?.values() ?? [])].filter(
      (i) => i.type_id === 'comments.mention',
    );
    expect(mentions).toEqual([
      expect.objectContaining({
        class: 'mention',
        primary_action: 'reply',
        subject_ref: 'T-1',
        title: 'You were mentioned in a comment on T-1',
      }),
    ]);
    const reused = await create({ ...body, body_md: 'Other' }, 'comment-key');
    expect(reused.status).toBe(422);
    expect(await reused.json()).toMatchObject({ code: 'idempotency_key_reused' });
  });

  it('coalesces concurrent creates with the same Idempotency-Key', async () => {
    const body = { subject: 'T-1', body_md: 'Only once @tom' };
    const before = (await list()).items.length;
    const replies: unknown[] = await Promise.all(
      Array.from(
        { length: 3 },
        async () => (await create(body, 'concurrent')).json() as Promise<unknown>,
      ),
    );
    expect(replies[1]).toEqual(replies[0]);
    expect(replies[2]).toEqual(replies[0]);
    expect((await list()).items).toHaveLength(before + 1);
    expect(
      [...(mockInbox.items.get(tom)?.values() ?? [])].filter(
        (i) => i.type_id === 'comments.mention',
      ),
    ).toHaveLength(1);
  });

  it('flattens replies, notifies participants once and gives mentions precedence', async () => {
    required(mockInbox.items.get(maya)).clear();
    const root = required(
      (await list()).items.find((c) => !c.parent_id && c.author_user_id === maya),
    );
    startMockSession(tom);
    const reply = (await (
      await create({ subject: 'T-1', parent_id: root.id, body_md: 'Reply' })
    ).json()) as Page['items'][number];
    // A member, not Gwen: guests see only the tasks they are principals of.
    startMockSession(ines);
    const nested = (await (
      await create({ subject: 'T-1', parent_id: reply.id, body_md: 'Thanks @tom' })
    ).json()) as Page['items'][number];
    expect(nested.parent_id).toBe(root.id);
    const forMaya = [...(mockInbox.items.get(maya)?.values() ?? [])].filter(
      (i) => i.group_key === `comments.reply:${root.id}`,
    );
    expect(forMaya).toHaveLength(2);
    const forTom = [...(mockInbox.items.get(tom)?.values() ?? [])];
    expect(forTom.filter((i) => i.type_id === 'comments.mention')).toHaveLength(1);
    expect(forTom.filter((i) => i.type_id === 'comments.reply')).toHaveLength(0);
    expect(
      (await create({ subject: 'T-2', parent_id: root.id, body_md: 'Wrong subject' })).status,
    ).toBe(422);
  });

  it('honours author/admin checks, If-Match, expected_version, edits and tombstones', async () => {
    const own = required(
      (await list()).items.find((c) => c.author_user_id === maya && !c.parent_id),
    );
    startMockSession(tom);
    expect((await request(`comments/${own.id}`, 'PATCH', { body_md: 'No' })).status).toBe(403);
    expect((await request(`comments/${own.id}`, 'DELETE')).status).toBe(403);
    startMockSession(maya);
    const edited = await request(
      `comments/${own.id}`,
      'PATCH',
      { body_md: 'Edited' },
      { 'If-Match': '"1"' },
    );
    expect(edited.status).toBe(200);
    expect(await edited.json()).toMatchObject({
      body_md: 'Edited',
      version: 2,
    });
    const stale = await request(
      `comments/${own.id}`,
      'PATCH',
      { body_md: 'Stale' },
      { 'If-Match': '"1"' },
    );
    expect(stale.status).toBe(412);
    expect(typeof (await list()).items.find((c) => c.id === own.id)?.edited_at).toBe('string');
    expect(await stale.json()).toMatchObject({ code: 'version_conflict', current: { version: 2 } });
    expect(
      (await request(`comments/${own.id}`, 'PATCH', { body_md: 'Stale', expected_version: 1 }))
        .status,
    ).toBe(412);
    expect(
      (await request(`comments/${own.id}`, 'DELETE', undefined, { 'If-Match': '"1"' })).status,
    ).toBe(412);
    expect(
      (await request(`comments/${own.id}`, 'DELETE', undefined, { 'If-Match': '"2"' })).status,
    ).toBe(204);
    expect((await list()).items.find((c) => c.id === own.id)).toMatchObject({
      body_md: '',
      version: 3,
    });
    expect(typeof (await list()).items.find((c) => c.id === own.id)?.deleted_at).toBe('string');
    expect((await list()).items.some((c) => c.parent_id === own.id)).toBe(true);
    const other = required((await list()).items.find((c) => c.author_user_id === tom));
    expect(
      (await request(`comments/${other.id}`, 'PATCH', { body_md: 'Admin cannot edit' })).status,
    ).toBe(403);
    expect((await request(`comments/${other.id}`, 'DELETE')).status).toBe(204);
  });

  it('validates body bytes, empty text, CSRF, failure toggles and per-page delays', async () => {
    for (const body_md of ['', '  ', 'é'.repeat(32769)])
      expect((await create({ subject: 'T-1', body_md })).status).toBe(422);
    expect(
      (
        await request(
          'comments',
          'POST',
          { subject: 'T-1', body_md: 'Hi' },
          { 'X-CSRF-Token': 'bad' },
        )
      ).status,
    ).toBe(403);
    mockComments.failNext = 503;
    expect((await request('comments?subject=T-1')).status).toBe(503);
    seedMockComments('T-1', 3);
    const first = await list('subject=T-1&limit=1');
    mockComments.delayMs = (query) => (query.get('cursor') ? 25 : 0);
    await list(`subject=T-1&limit=1&cursor=${encodeURIComponent(required(first.next_cursor))}`);
    const logged = required(mockComments.requests.at(-1));
    expect(logged.query.get('cursor')).toBe(first.next_cursor);
    expect(required(logged.endedAt) - logged.startedAt).toBeGreaterThanOrEqual(20);
  });
});

describe('server mention vectors @SHL-FR-32', () => {
  it.each([
    ['hi @maya and @Jo.Lee, then @maya again', ['maya', 'Jo.Lee']],
    ['@Maya @maya @MAYA', ['Maya']],
    ['(@a1) [@b2] "@c3"', ['a1', 'b2', 'c3']],
    ['thanks @maya. @jo- @a.b_c-d_', ['maya', 'jo', 'a.b_c-d']],
    ['maya@wrapt.example a@b @@maya @ @-bad @.bad @_bad @maya@wrapt.example', []],
    ['use `@maya` and ``@tom``', []],
    ['`x` @maya `y`', ['maya']],
    ['a ` @maya', ['maya']],
    ['``a ` @maya', ['maya']],
    ['```\n@maya\n```\n@jo', ['jo']],
    ['~~~rust\n@maya\n~~~', []],
    ['````\n```\n@maya\n```\n````', []],
    ['```\n@maya', []],
    ['```\n@maya\n~~~\n@jo\n```', []],
    ['    ```\n@maya', ['maya']],
    ['   ```\n@maya\n   ```\n@jo', ['jo']],
    [
      'https://example.example/@maya http://example.example/x?u=@maya www.example.example/@maya <maya@wrapt.example> [link](/people/@maya)',
      [],
    ],
    ['[@maya](https://example.example) @jo', ['maya', 'jo']],
    ['[a](/x) @jo', ['jo']],
    ['\\@maya @jo', ['jo']],
    ['@' + 'a'.repeat(40), []],
    ['@' + 'a'.repeat(39), ['a'.repeat(39)]],
    ['héllo @maya wörld @jo', ['maya', 'jo']],
    ['é@maya 日本@maya @mayaé @maya@x', []],
    ['` < ]( [x](', []],
  ])('extracts %j', (text, expected) => {
    expect(extractHandles(text)).toEqual(expected);
  });
});

function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Expected a value');
  return value;
}
