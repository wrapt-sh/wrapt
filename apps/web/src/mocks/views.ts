import type { Paths } from '@wrapt/api-client/client';
import { http, HttpResponse, type HttpHandler } from 'msw';
import {
  authenticate,
  authenticateUnsafe,
  etag,
  expectedVersion,
  jsonBody,
  listParams,
  object,
  problem,
  roleOf,
  versionConflict,
} from './http';

type Dto =
  Paths['/api/v1/views']['get']['responses'][200]['content']['application/json']['items'][number];
/** These two opaque JSON objects are Record<string, never> in the generated schema. */
export type MockView = Omit<Dto, 'query' | 'layout'> & {
  query: Record<string, unknown>;
  layout: Record<string, unknown>;
};
export const mockViews = { items: new Map<string, MockView>() };
export function resetMockViews(): void {
  mockViews.items.clear();
}

const queryKeys = ['filter', 'text', 'sort', 'group_by', 'limit', 'cursor', 'include_total'];
const ops = [
  'eq',
  'neq',
  'lt',
  'lte',
  'gt',
  'gte',
  'between',
  'in',
  'not_in',
  'contains',
  'starts_with',
  'contains_any',
  'contains_all',
  'is_null',
  'is_empty',
  'has',
];
function filterValid(value: unknown, depth = 0): boolean {
  if (!object(value) || depth > 64) return false;
  if (Object.keys(value).length === 1 && (Array.isArray(value.and) || Array.isArray(value.or)))
    return ((value.and ?? value.or) as unknown[]).every((child) => filterValid(child, depth + 1));
  return (
    Object.keys(value).every((k) => ['field', 'op', 'value'].includes(k)) &&
    typeof value.field === 'string' &&
    ops.includes(String(value.op))
  );
}
const limitValid = (n: unknown) => Number.isInteger(n) && Number(n) >= 1 && Number(n) <= 200;
function queryValid(value: unknown): value is Record<string, unknown> {
  if (!object(value) || Object.keys(value).some((k) => !queryKeys.includes(k))) return false;
  if (value.filter != null && !filterValid(value.filter)) return false;
  if (value.text != null && typeof value.text !== 'string') return false;
  if (value.cursor != null && typeof value.cursor !== 'string') return false;
  if ('include_total' in value && typeof value.include_total !== 'boolean') return false;
  if ('limit' in value && !limitValid(value.limit)) return false;
  if (
    'sort' in value &&
    (!Array.isArray(value.sort) ||
      !value.sort.every(
        (s) =>
          object(s) &&
          Object.keys(s).every((k) => ['field', 'dir'].includes(k)) &&
          typeof s.field === 'string' &&
          (s.dir === undefined || s.dir === 'asc' || s.dir === 'desc'),
      ))
  )
    return false;
  if (
    value.group_by != null &&
    (!object(value.group_by) ||
      typeof value.group_by.field !== 'string' ||
      Object.keys(value.group_by).some(
        (k) => !['field', 'per_group_limit', 'group_key'].includes(k),
      ) ||
      ('per_group_limit' in value.group_by && !limitValid(value.group_by.per_group_limit)))
  )
    return false;
  return true;
}
function layoutValid(value: unknown): value is Record<string, unknown> {
  return object(value) && new TextEncoder().encode(JSON.stringify(value)).length <= 16384;
}
/** RFC 7396, including nested null removals in query/layout. */
function merge(target: unknown, patch: unknown): unknown {
  if (!object(patch)) return patch;
  const result: Record<string, unknown> = object(target) ? { ...target } : {};
  for (const [key, value] of Object.entries(patch)) {
    if (value === null) Reflect.deleteProperty(result, key);
    else
      Object.defineProperty(result, key, {
        value: merge(result[key], value),
        writable: true,
        enumerable: true,
        configurable: true,
      });
  }
  return result;
}
const collectionValid = (value: unknown) =>
  typeof value === 'string' && /^[a-z][a-z0-9_]{0,63}$/.test(value);
const nameValid = (value: unknown) =>
  typeof value === 'string' &&
  Array.from(value.trim()).length >= 1 &&
  Array.from(value.trim()).length <= 120;

export const viewHandlers: HttpHandler[] = [
  http.get('/api/v1/views', ({ request }) => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['collection']);
    if (params instanceof Response) return params;
    const collection = params.get('collection');
    if (collection !== null && !collectionValid(collection)) return problem(422, 'invalid_query');
    const items = [...mockViews.items.values()]
      .filter(
        (v) =>
          (v.owner_id === auth.session.userId || (v.shared && roleOf(auth) !== 'guest')) &&
          (collection === null || collection === v.collection),
      )
      .sort(
        (a, b) =>
          a.rank - b.rank || a.created_at.localeCompare(b.created_at) || a.id.localeCompare(b.id),
      )
      .slice(0, 1000);
    return HttpResponse.json({ items, next_cursor: null });
  }),
  http.post('/api/v1/views', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (body.shared === true && roleOf(auth) === 'guest') return problem(403, 'forbidden');
    if (
      !collectionValid(body.collection) ||
      !nameValid(body.name) ||
      !queryValid(body.query) ||
      !layoutValid(body.layout ?? {}) ||
      (body.shared != null && typeof body.shared !== 'boolean') ||
      (body.rank != null && !Number.isSafeInteger(body.rank))
    )
      return problem(422, 'validation_failed');
    if (
      [...mockViews.items.values()].filter((v) => v.owner_id === auth.session.userId).length >= 500
    )
      return problem(422, 'validation_failed', 'A person may keep at most 500 saved views');
    const now = new Date().toISOString();
    const view: MockView = {
      id: crypto.randomUUID(),
      collection: String(body.collection),
      name: String(body.name).trim(),
      query: body.query,
      layout: (body.layout ?? {}) as Record<string, unknown>,
      shared: body.shared === true,
      rank: Number(body.rank ?? 0),
      owner_id: auth.session.userId,
      created_at: now,
      updated_at: now,
      version: 1,
    };
    mockViews.items.set(view.id, view);
    return HttpResponse.json(view, {
      status: 201,
      headers: { ...etag(1), Location: `/api/v1/views?collection=${view.collection}` },
    });
  }),
  ...(['PATCH', 'DELETE'] as const).map((method) => {
    const handler = method === 'PATCH' ? http.patch : http.delete;
    return handler<{ id: string }>('/api/v1/views/:id', async ({ params, request }) => {
      const auth = authenticateUnsafe(request);
      if (auth instanceof Response) return auth;
      const view = mockViews.items.get(params.id);
      if (
        !view ||
        !(view.owner_id === auth.session.userId || (view.shared && roleOf(auth) !== 'guest'))
      )
        return problem(404, 'not_found');
      if (
        view.owner_id !== auth.session.userId &&
        (method !== 'DELETE' || roleOf(auth) !== 'admin')
      )
        return problem(403, 'forbidden');
      const body = method === 'DELETE' ? {} : await jsonBody(request);
      if (body instanceof Response) return body;
      const expected = expectedVersion(request, body.expected_version);
      if (expected instanceof Response) return expected;
      if (expected !== undefined && expected !== view.version) return versionConflict(view);
      if (method === 'DELETE') {
        mockViews.items.delete(view.id);
        return new HttpResponse(null, { status: 204 });
      }
      if (body.shared === true && roleOf(auth) === 'guest') return problem(403, 'forbidden');
      const query = body.query == null ? view.query : merge(view.query, body.query);
      const layout = body.layout == null ? view.layout : merge(view.layout, body.layout);
      if (
        (body.name != null && !nameValid(body.name)) ||
        (body.query != null && !object(body.query)) ||
        !queryValid(query) ||
        !layoutValid(layout) ||
        (body.shared != null && typeof body.shared !== 'boolean') ||
        (body.rank != null && !Number.isSafeInteger(body.rank))
      )
        return problem(422, 'validation_failed');
      const next: MockView = {
        ...view,
        name: typeof body.name === 'string' ? body.name.trim() : view.name,
        query,
        layout,
        shared: body.shared == null ? view.shared : body.shared,
        rank: body.rank == null ? view.rank : Number(body.rank),
        version: view.version + 1,
        updated_at: new Date().toISOString(),
      };
      mockViews.items.set(view.id, next);
      return HttpResponse.json(next, { headers: etag(next.version) });
    });
  }),
];
