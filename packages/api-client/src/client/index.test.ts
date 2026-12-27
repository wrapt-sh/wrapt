import { describe, expect, expectTypeOf, it } from 'vitest';
import type { paths as WidgetPaths } from '../generated/fixtures/widgets.ts';
import {
  type ApiClient,
  createApiClient as createClient,
  isProblem,
  type Paths,
  type Problem,
} from './index.ts';
import type { components } from '../generated/schema.ts';

/** The widgets fixture's client: its paths are test-only types, not the app's `paths` (D24). */
const createApiClient = (options: Parameters<typeof createClient>[0]) =>
  createClient<WidgetPaths>(options);

interface Seen {
  method: string;
  url: string;
  headers: Headers;
  body: string;
}

/** A fake fetch that records each request and answers with the next canned response. */
function fakeFetch(...responses: Response[]) {
  const seen: Seen[] = [];
  const fetch = async (input: Request): Promise<Response> => {
    seen.push({
      method: input.method,
      url: input.url,
      headers: input.headers,
      body: await input.clone().text(),
    });
    const next = responses.shift();
    if (!next) throw new Error('unexpected request');
    return next;
  };
  return { fetch: fetch as typeof globalThis.fetch, seen };
}

const widget = {
  id: '0190a1b2-0000-7000-8000-000000000001',
  key: 'WG-12',
  title: 'Sample widget',
  labels: [],
  created_at: '2026-10-22T10:00:00Z',
};

const json = (body: unknown, status = 200, type = 'application/json') =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': type } });

const notFound = {
  type: '/problems/not_found',
  title: 'Not found',
  status: 404,
  code: 'not_found',
  detail: 'No widget WG-99.',
};

const base = 'https://api.example';

describe('createApiClient', () => {
  it('returns typed data for GET /api/v1/widgets/{key}', async () => {
    const { fetch, seen } = fakeFetch(json(widget));
    const client = createApiClient({ baseUrl: base, fetch });
    const { data, error } = await client.GET('/api/v1/widgets/{key}', {
      params: { path: { key: 'WG-12' } },
    });
    expect(error).toBeUndefined();
    expect(data?.key).toBe('WG-12');
    expect(data?.id).toBe(widget.id);
    expect(seen[0]?.url).toBe(`${base}/api/v1/widgets/WG-12`);
  });

  it('turns an application/problem+json 404 into a Problem error', async () => {
    const { fetch } = fakeFetch(json(notFound, 404, 'application/problem+json'));
    const client = createApiClient({ baseUrl: base, fetch });
    const { data, error, response } = await client.GET('/api/v1/widgets/{key}', {
      params: { path: { key: 'WG-99' } },
    });
    expect(data).toBeUndefined();
    expect(response.status).toBe(404);
    expect(isProblem(error)).toBe(true);
    if (isProblem(error)) expect(error.code).toBe('not_found');
  });

  it('sends Harness-Client when given, and not otherwise', async () => {
    const named = fakeFetch(json(widget));
    await createApiClient({ baseUrl: base, fetch: named.fetch, client: 'web/1.2.3' }).GET(
      '/api/v1/widgets/{key}',
      { params: { path: { key: 'WG-12' } } },
    );
    expect(named.seen[0]?.headers.get('Harness-Client')).toBe('web/1.2.3');

    const anon = fakeFetch(json(widget));
    await createApiClient({ baseUrl: base, fetch: anon.fetch }).GET('/api/v1/widgets/{key}', {
      params: { path: { key: 'WG-12' } },
    });
    expect(anon.seen[0]?.headers.has('Harness-Client')).toBe(false);
  });

  it('sets X-CSRF-Token and a JSON Content-Type on PATCH', async () => {
    const { fetch, seen } = fakeFetch(json(widget));
    const client = createApiClient({ baseUrl: base, fetch, csrfToken: () => 'fake-csrf-token' });
    await client.PATCH('/api/v1/widgets/{key}', {
      params: { path: { key: 'WG-12' } },
      body: { title: 'Renamed' },
    });
    expect(seen[0]?.method).toBe('PATCH');
    expect(seen[0]?.headers.get('X-CSRF-Token')).toBe('fake-csrf-token');
    expect(seen[0]?.headers.get('Content-Type')).toContain('application/json');
    expect(seen[0]?.body).toBe('{"title":"Renamed"}');
  });

  it('sets X-CSRF-Token and a JSON Content-Type on a bodyless DELETE', async () => {
    const { fetch, seen } = fakeFetch(new Response(null, { status: 204 }));
    const client = createApiClient({ baseUrl: base, fetch, csrfToken: () => 'fake-csrf-token' });
    // The widget spec has no DELETE operation; a raw request exercises the middleware.
    await client.request(
      'DELETE' as never,
      '/api/v1/widgets/{key}' as never,
      {
        params: { path: { key: 'WG-12' } },
      } as never,
    );
    expect(seen[0]?.method).toBe('DELETE');
    expect(seen[0]?.headers.get('X-CSRF-Token')).toBe('fake-csrf-token');
    expect(seen[0]?.headers.get('Content-Type')).toBe('application/json');
    expect(seen[0]?.body).toBe('');
  });

  it('reads the token on every request, and omits it when the getter returns undefined', async () => {
    let token: string | undefined = 'first-fake-token';
    const { fetch, seen } = fakeFetch(json(widget), json(widget));
    const client = createApiClient({ baseUrl: base, fetch, csrfToken: () => token });
    const call = () =>
      client.PATCH('/api/v1/widgets/{key}', {
        params: { path: { key: 'WG-12' } },
        body: { title: 'x' },
      });
    await call();
    token = undefined;
    await call();
    expect(seen[0]?.headers.get('X-CSRF-Token')).toBe('first-fake-token');
    expect(seen[1]?.headers.has('X-CSRF-Token')).toBe(false);
  });

  it('sends neither X-CSRF-Token nor Content-Type on GET', async () => {
    const { fetch, seen } = fakeFetch(json(widget));
    const client = createApiClient({ baseUrl: base, fetch, csrfToken: () => 'fake-csrf-token' });
    await client.GET('/api/v1/widgets/{key}', { params: { path: { key: 'WG-12' } } });
    expect(seen[0]?.headers.has('X-CSRF-Token')).toBe(false);
    expect(seen[0]?.headers.has('Content-Type')).toBe(false);
  });
});

describe('isProblem', () => {
  const ok = { type: '/problems/conflict', title: 'Conflict', status: 409, code: 'conflict' };

  it('accepts a Problem', () => {
    expect(isProblem(ok)).toBe(true);
  });

  it.each([
    ['null', null],
    ['a string', 'problem'],
    ['an array', [ok]],
    ['no type', { ...ok, type: undefined }],
    ['numeric title', { ...ok, title: 7 }],
    ['string status', { ...ok, status: '409' }],
    ['no code', { ...ok, code: undefined }],
    ['numeric code', { ...ok, code: 409 }],
  ])('rejects %s', (_name, value) => {
    expect(isProblem(value)).toBe(false);
  });
});

describe('types', () => {
  it('exposes the generated paths and the Problem shape', () => {
    expectTypeOf<Paths['/api/v1/bootstrap']['get']>().not.toBeNever();
    expectTypeOf<Paths>().not.toHaveProperty('/api/v1/widgets/{key}');
    type Ok =
      WidgetPaths['/api/v1/widgets/{key}']['get']['responses'][200]['content']['application/json'];
    expectTypeOf<Ok['key']>().toEqualTypeOf<string>();
    expectTypeOf<Problem['status']>().toEqualTypeOf<number>();
  });
});

describe('ApiClient type', () => {
  it('keeps the server paths: endpoint arguments and responses are typed, not never', async () => {
    const client: ApiClient = createClient({
      baseUrl: 'http://localhost',
      fetch: () => Promise.resolve(Response.json({})),
    });
    const { data } = await client.GET('/api/v1/bootstrap');
    const typed: components['schemas']['Bootstrap'] | undefined = data;
    expectTypeOf(typed).not.toBeNever();
    expectTypeOf(data).toExtend<components['schemas']['Bootstrap'] | undefined>();
  });
});
