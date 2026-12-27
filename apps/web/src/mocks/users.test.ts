import type { UserSummary, UserSummaryPage } from '@wrapt/api-client/platform';
import { describe, expect, it } from 'vitest';
import { mockServer, request, maya, tom, gwen, required } from './test-helpers';
import { endMockSession, mockState, startMockSession } from './state';
import { MOCK_USERS } from './fixtures';
import { mockUserGroups, SYSTEM_USER_ID } from './users';

mockServer(() => undefined);
const list = async (params = '') =>
  (await request(`users${params}`)).json() as Promise<UserSummaryPage>;
const body = async (path: string) =>
  (await request(path)).json() as Promise<{ items: UserSummary[] }>;

describe('mock people directory D3–D7 @SHL-FR-31', () => {
  it.each(['users', `users/${tom}`, 'users:batchGet?handles=@tom'])(
    'requires authentication for %s',
    async (path) => {
      endMockSession();
      expect((await request(path)).status).toBe(401);
    },
  );
  it('lists active minimal profiles, includes inactive explicitly, and never lists the system user', async () => {
    const active = await list();
    expect(active.items.map((p) => p.handle)).toEqual([
      '@gwen',
      '@ines',
      '@maya',
      '@omar',
      '@priya',
      '@tom',
      '@tom_',
    ]);
    expect(active.items.every((p) => p.active)).toBe(true);
    const all = await list('?include_inactive=true');
    expect(all.items.map((p) => p.handle)).toContain('@lena');
    expect(all.items.find((p) => p.handle === '@lena')?.active).toBe(false);
    for (const p of all.items)
      expect(Object.keys(p).sort()).toEqual([
        'active',
        'avatar_url',
        'display_name',
        'handle',
        'id',
      ]);
    expect(all.items.some((p) => p.id === SYSTEM_USER_ID)).toBe(false);
  });
  it('limits a guest to self and group co-members in search, id and handle lookups, including inactive', async () => {
    startMockSession(gwen);
    expect(mockUserGroups.get(gwen)).toEqual(mockUserGroups.get(tom));
    expect((await list()).items.map((p) => p.id).sort()).toEqual([gwen, tom].sort());
    expect((await request(`users/${maya}`)).status).toBe(404);
    expect((await request('users/@maya')).status).toBe(404);
    expect(
      (await body(`users:batchGet?ids=${maya},${tom},${gwen}`)).items.map((p) => p.id),
    ).toEqual([tom, gwen]);
    required(mockState.users.find((p) => p.id === tom)).status = 'suspended';
    expect((await list()).items.map((p) => p.id)).toEqual([gwen]);
    expect((await list('?include_inactive=true')).items.map((p) => p.id).sort()).toEqual(
      [gwen, tom].sort(),
    );
    expect((await body(`users:batchGet?ids=${tom}`)).items[0]?.active).toBe(false);
  });
  it('a guest without groups sees only themself, while system id remains visible', async () => {
    required(mockState.users.find((p) => p.id === maya)).role = 'guest';
    expect((await list('?include_inactive=true')).items.map((p) => p.id)).toEqual([maya]);
    expect((await request(`users/${SYSTEM_USER_ID}`)).status).toBe(200);
  });
  it('returns system by id only, equal profiles by id and encoded handle, and identical not-found errors', async () => {
    const byId: unknown = await (await request(`users/${tom}`)).json();
    expect(await (await request('users/%40TOM')).json()).toEqual(byId);
    expect(await (await request(`users/${SYSTEM_USER_ID}`)).json()).toMatchObject({
      display_name: 'Wrapt',
      active: true,
    });
    expect((await request('users/@system')).status).toBe(404);
    expect((await body(`users:batchGet?ids=${SYSTEM_USER_ID}&handles=@system`)).items).toHaveLength(
      1,
    );
    const missing = await request('users/not-a-uuid');
    const unknown = await request('users/0192f3a0-0000-7000-8000-999999999999');
    expect(missing.status).toBe(404);
    expect(await missing.json()).toEqual(await unknown.json());
  });
  it('normalises search, folds accents, matches word prefixes and sorts exact handle before prefix before name', async () => {
    const base = required(mockState.users[0]);
    mockState.users = [
      { ...base, id: maya, display_name: 'Ines Moreau', handle: '@ines' },
      { ...base, id: tom, display_name: 'Bea Stone', handle: '@ines.b' },
      { ...base, id: gwen, display_name: 'Inessa Wolf', handle: '@iwolf' },
      {
        ...base,
        id: '0192f3a0-0000-7000-8000-000000000010',
        display_name: 'José Álvarez',
        handle: '@jose.a',
      },
    ];
    expect((await list('?q=%20%40INES%20')).items.map((p) => p.id)).toEqual([maya, tom, gwen]);
    expect((await list('?q=alva')).items.map((p) => p.handle)).toEqual(['@jose.a']);
    expect((await list('?q=of')).items).toEqual([]);
    for (const q of ['%', '_', '\\'])
      expect((await list(`?q=${encodeURIComponent(q)}`)).items).toEqual([]);
    expect((await list('?q=%20%20')).items).toHaveLength(4);
  });
  it('paginates without duplicates and binds cursors to normalised query and inactive flag', async () => {
    const full = await list('?include_inactive=true');
    const ids: string[] = [];
    let page = await list('?include_inactive=true&limit=2');
    const firstCursor = required(page.next_cursor);
    for (;;) {
      ids.push(...page.items.map((p) => p.id));
      if (!page.next_cursor) break;
      page = await list(`?include_inactive=true&limit=2&cursor=${page.next_cursor}`);
    }
    expect(ids).toEqual(full.items.map((p) => p.id));
    for (const params of ['', '&q=to']) {
      const response = await request(`users?cursor=${firstCursor}${params}`);
      expect(response.status).toBe(400);
      expect(await response.json()).toMatchObject({ code: 'cursor_mismatch' });
    }
    required(mockState.users[0]).handle = '@a';
    required(mockState.users[1]).handle = '@ab';
    const query = await list('?q=a&limit=1');
    const mismatch = await request(`users?q=b&cursor=${required(query.next_cursor)}`);
    expect(mismatch.status).toBe(400);
    expect(await mismatch.json()).toMatchObject({ code: 'cursor_mismatch' });
  });
  it.each([
    '?limit=0',
    '?limit=51',
    '?limit=-1',
    '?include_inactive=yes',
    '?other=x',
    '?q=a&q=b',
    '?q=' + 'a'.repeat(65),
    '?cursor=invalid',
    '?q=%ZZ',
    '?q=%FF',
    '?q=%E0%A4',
  ])('rejects invalid query %s', async (params) => {
    const response = await request(`users${params}`);
    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ code: 'invalid_query' });
  });
  it('deduplicates ids and case-insensitive handles, orders ids first, and resolves inactive and missing keys', async () => {
    const lena = required(MOCK_USERS.find((p) => p.user.handle === '@lena'));
    const page = await body(
      `users:batchGet?ids=${tom},${tom},${lena.user.id}&handles=@MAYA,tom,@ghost`,
    );
    expect(page.items.map((p) => p.handle)).toEqual(['@tom', '@lena', '@maya']);
    expect(page.items[1]?.active).toBe(false);
  });
  it('caps distinct keys at 100 while permitting duplicated keys', async () => {
    const ids = Array.from(
      { length: 101 },
      (_, n) => `0192f3a0-0000-7000-8000-${String(n).padStart(12, '0')}`,
    );
    expect((await request(`users:batchGet?ids=${ids.slice(0, 100).join(',')}`)).status).toBe(200);
    expect((await request(`users:batchGet?ids=${ids.join(',')}`)).status).toBe(400);
    expect(
      (
        await request(
          `users:batchGet?handles=${Array.from({ length: 150 }, () => '@tom').join(',')}`,
        )
      ).status,
    ).toBe(200);
  });
  it.each([
    '',
    '?ids=nope',
    '?handles=bad%20handle',
    '?ids=',
    '?handles=',
    '?unknown=x',
    '?handles=tom&handles=maya',
  ])('rejects invalid batch %s', async (params) => {
    const response = await request(`users:batchGet${params}`);
    expect(response.status).toBe(400);
    expect(await response.json()).toMatchObject({ code: 'invalid_query' });
  });
});
