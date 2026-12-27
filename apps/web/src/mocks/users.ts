import type { AdminUser, UserSummary } from '@wrapt/api-client/platform';
import { http, HttpResponse } from 'msw';
import { authenticate, object, problem, roleOf, type Authed } from './http';
import { MOCK_USERS } from './fixtures';
import { mockState } from './state';

export const SYSTEM_USER_ID = '00000000-0000-7000-8000-000000000001';
/** Gwen and Tom share a context; other users have no group membership in this fixture. */
export const mockUserGroups: ReadonlyMap<string, readonly string[]> = new Map(
  MOCK_USERS.filter((person) => ['@gwen', '@tom'].includes(person.user.handle)).map((person) => [
    person.user.id,
    ['directory-example'],
  ]),
);
const system: UserSummary = {
  id: SYSTEM_USER_ID,
  handle: '@system',
  display_name: 'Wrapt',
  avatar_url: null,
  active: true,
};
const uuid = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const handle = /^[a-z0-9][a-z0-9._-]{0,38}$/;
const normalise = (value: string) => value.trim().replace(/^@/, '').toLowerCase();
const fold = (value: string) => value.normalize('NFD').replace(/\p{M}/gu, '').toLowerCase();
const invalid = (name: string) =>
  problem(400, 'invalid_query', 'Invalid query parameter', {
    errors: [
      {
        pointer: `/${name.replaceAll('~', '~0').replaceAll('/', '~1')}`,
        code: 'invalid_parameter',
        message: 'Invalid directory parameter',
      },
    ],
  });
function paramsOf(request: Request, keys: readonly string[]): URLSearchParams | Response {
  const url = new URL(request.url);
  try {
    // URLSearchParams replaces malformed UTF-8; the real server refuses it instead.
    for (const part of url.search.slice(1).split('&'))
      decodeURIComponent(part.replaceAll('+', ' '));
  } catch {
    return invalid('query');
  }
  const params = url.searchParams,
    seen = new Set<string>();
  for (const [key] of params) {
    if (!keys.includes(key) || seen.has(key)) return invalid(key);
    seen.add(key);
  }
  return params;
}
function summary(user: AdminUser): UserSummary {
  return {
    id: user.id,
    handle: user.handle,
    display_name: user.display_name,
    avatar_url: user.avatar_url,
    active: user.status === 'active',
  };
}
function visible(auth: Authed, user: AdminUser): boolean {
  if (user.id === SYSTEM_USER_ID) return false;
  if (roleOf(auth) !== 'guest' || user.id === auth.session.userId) return true;
  const groups = mockUserGroups.get(auth.session.userId) ?? [];
  return (mockUserGroups.get(user.id) ?? []).some((group) => groups.includes(group));
}
function lookup(auth: Authed, key: string, byId: boolean): UserSummary | undefined {
  if (byId && key === SYSTEM_USER_ID) return system;
  const user = mockState.users.find(
    (user) =>
      visible(auth, user) &&
      (byId ? user.id.toLowerCase() === key : normalise(user.handle) === key),
  );
  return user ? summary(user) : undefined;
}
// A cursor fingerprint binds the normalised filters, like the server's opaque query hash.
function queryHash(q: string, inactive: boolean): string {
  let hash = 2166136261;
  const value = JSON.stringify([q, inactive]);
  for (let i = 0; i < value.length; i++)
    hash = Math.imul(hash ^ value.charCodeAt(i), 16777619) >>> 0;
  return hash.toString(16).padStart(8, '0');
}
interface Cursor {
  bucket: number;
  name: string;
  id: string;
  hash: string;
}
function encode(cursor: Cursor): string {
  return btoa(String.fromCharCode(...new TextEncoder().encode(JSON.stringify(cursor))))
    .replaceAll('+', '-')
    .replaceAll('/', '_')
    .replace(/=+$/, '');
}
function decode(raw: string): Cursor | undefined {
  try {
    if (!/^[A-Za-z0-9_-]+$/.test(raw)) return undefined;
    const value: unknown = JSON.parse(
      new TextDecoder().decode(
        Uint8Array.from(atob(raw.replaceAll('-', '+').replaceAll('_', '/')), (char) =>
          char.charCodeAt(0),
        ),
      ),
    );
    if (
      !object(value) ||
      !Number.isInteger(value.bucket) ||
      Number(value.bucket) < 0 ||
      Number(value.bucket) > 2 ||
      typeof value.name !== 'string' ||
      typeof value.id !== 'string' ||
      !uuid.test(value.id) ||
      typeof value.hash !== 'string' ||
      !/^[0-9a-f]{8}$/.test(value.hash)
    )
      return undefined;
    return value as unknown as Cursor;
  } catch {
    return undefined;
  }
}
const compare = (
  a: Pick<Cursor, 'bucket' | 'name' | 'id'>,
  b: Pick<Cursor, 'bucket' | 'name' | 'id'>,
) =>
  a.bucket - b.bucket ||
  (a.name < b.name ? -1 : a.name > b.name ? 1 : 0) ||
  (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

export const userHandlers = [
  http.get('/api/v1/users', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = paramsOf(request, ['q', 'include_inactive', 'cursor', 'limit']);
    if (params instanceof Response) return params;
    const q = normalise(params.get('q') ?? ''),
      inactive = params.get('include_inactive') ?? 'false',
      rawLimit = params.get('limit') ?? '20';
    if (Array.from(q).length > 64) return invalid('q');
    if (!['true', 'false'].includes(inactive)) return invalid('include_inactive');
    if (!/^\d+$/.test(rawLimit) || Number(rawLimit) < 1 || Number(rawLimit) > 50)
      return invalid('limit');
    const includeInactive = inactive === 'true',
      hash = queryHash(q, includeInactive),
      rawCursor = params.get('cursor');
    const cursor = rawCursor === null ? undefined : decode(rawCursor);
    if (rawCursor !== null && !cursor) return invalid('cursor');
    if (cursor && cursor.hash !== hash)
      return problem(400, 'cursor_mismatch', 'Cursor belongs to a different query');
    const needle = fold(q);
    const rows = mockState.users
      .filter((user) => visible(auth, user) && (includeInactive || user.status === 'active'))
      .flatMap((user) => {
        const name = fold(user.display_name),
          bare = fold(normalise(user.handle));
        const bucket =
          !needle || bare === needle
            ? 0
            : bare.startsWith(needle)
              ? 1
              : name.split(' ').some((word) => word.startsWith(needle))
                ? 2
                : -1;
        return bucket < 0 ? [] : [{ user, bucket, name, id: user.id }];
      })
      .sort(compare)
      .filter((row) => !cursor || compare(row, cursor) > 0);
    const page = rows.slice(0, Number(rawLimit)),
      last = page.at(-1);
    return HttpResponse.json({
      items: page.map((row) => summary(row.user)),
      next_cursor:
        last && rows.length > page.length
          ? encode({ bucket: last.bucket, name: last.name, id: last.id, hash })
          : null,
    });
  }),
  http.get('/api/v1/users\\:batchGet', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = paramsOf(request, ['ids', 'handles']);
    if (params instanceof Response) return params;
    const ids = params.has('ids')
      ? (params.get('ids') ?? '').split(',').map((id) => id.trim().toLowerCase())
      : [];
    const handles = params.has('handles')
      ? (params.get('handles') ?? '').split(',').map(normalise)
      : [];
    if (ids.some((id) => !uuid.test(id))) return invalid('ids');
    if (handles.some((value) => !handle.test(value))) return invalid('handles');
    const distinctIds = [...new Set(ids)],
      distinctHandles = [...new Set(handles)];
    if (
      distinctIds.length + distinctHandles.length < 1 ||
      distinctIds.length + distinctHandles.length > 100
    )
      return invalid('ids');
    const seen = new Set<string>(),
      items: UserSummary[] = [];
    for (const [keys, byId] of [
      [distinctIds, true],
      [distinctHandles, false],
    ] as const) {
      for (const key of keys) {
        const person = lookup(auth, key, byId);
        if (person && !seen.has(person.id)) {
          seen.add(person.id);
          items.push(person);
        }
      }
    }
    return HttpResponse.json({ items });
  }),
  http.get('/api/v1/users/:id', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const raw = String(params.id),
      byId = !raw.startsWith('@');
    const person = lookup(auth, byId ? raw.toLowerCase() : normalise(raw), byId);
    return person ? HttpResponse.json(person) : problem(404, 'not_found', 'Person not found');
  }),
];
