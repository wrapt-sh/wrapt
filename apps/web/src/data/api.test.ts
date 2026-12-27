import { ApiError } from '@wrapt/api-client/query';
import { MutationObserver } from '@tanstack/react-query';
import { describe, expect, it, vi } from 'vitest';
import { createAppApi, createUnavailableApi } from './api';
import { createAppQueryClient } from './query-client';
import { createSessionStore } from './session';

interface Call {
  url: string;
  method: string;
  headers: Headers;
  credentials: RequestCredentials;
  body: string;
}

function setup(
  respond: () => Response = () => Response.json({}),
  extra: Partial<Parameters<typeof createAppApi>[0]> = {},
) {
  const calls: Call[] = [];
  const fetchMock = vi.fn(async (input: Request) => {
    calls.push({
      url: input.url,
      method: input.method,
      headers: input.headers,
      credentials: input.credentials,
      body: await input.clone().text(),
    });
    return respond();
  });
  const session = createSessionStore();
  session.getState().setSession({ csrfToken: 'csrf-1', userId: 'u1', role: 'admin' });
  const onUnauthenticated = vi.fn();
  const api = createAppApi({
    baseUrl: 'http://app.example',
    release: '2026.10.23',
    session,
    onUnauthenticated,
    fetch: fetchMock as unknown as typeof fetch,
    ...extra,
  });
  return { api, calls, onUnauthenticated, session };
}

describe('createAppApi transport', () => {
  it('sends Harness-Client and credentials on GET, with no CSRF token or Idempotency-Key', async () => {
    const { api, calls } = setup();
    await api.getMe();
    const [call] = calls;
    expect(call?.url).toBe('http://app.example/api/v1/me');
    expect(call?.headers.get('Harness-Client')).toBe('web/2026.10.23');
    expect(call?.headers.get('X-CSRF-Token')).toBeNull();
    expect(call?.headers.get('Idempotency-Key')).toBeNull();
    expect(call?.credentials).toBe('same-origin');
  });

  it('sends X-CSRF-Token, a ULID Idempotency-Key and JSON on POST', async () => {
    const { api, calls } = setup();
    await api.createToken({ name: 'cli' });
    const h = calls[0]?.headers;
    expect(calls[0]?.method).toBe('POST');
    expect(h?.get('X-CSRF-Token')).toBe('csrf-1');
    expect(h?.get('Idempotency-Key')).toMatch(/^[0-9A-HJKMNP-TV-Z]{26}$/);
    expect(h?.get('Content-Type')).toBe('application/json');
    expect(calls[0]?.body).toBe('{"name":"cli"}');
  });

  it('uses merge-patch on PATCH and keeps a given Idempotency-Key', async () => {
    const { api, calls } = setup();
    await api.savePreferences({ theme: 'dark' }, { idempotencyKey: 'key-1' });
    expect(calls[0]?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    expect(calls[0]?.headers.get('Idempotency-Key')).toBe('key-1');
    expect(calls[0]?.headers.get('X-CSRF-Token')).toBe('csrf-1');
  });

  it('puts path params and the query in the URL and sends X-CSRF-Token on DELETE', async () => {
    const { api, calls } = setup(() => new Response(null, { status: 204 }));
    await api.revokeSession('a/b');
    expect(calls[0]?.url).toBe('http://app.example/api/v1/me/sessions/a%2Fb');
    expect(calls[0]?.method).toBe('DELETE');
    expect(calls[0]?.headers.get('X-CSRF-Token')).toBe('csrf-1');
    expect(calls[0]?.headers.get('Idempotency-Key')).toMatch(/^[0-9A-HJKMNP-TV-Z]{26}$/);
    await api.listUsers({ cursor: 'c1', limit: 5 });
    expect(calls[1]?.url).toBe('http://app.example/api/v1/admin/users?cursor=c1&limit=5');
  });

  it('answers {items} for the session and token lists, and a page for users', async () => {
    const sessions = { items: [{ id: 's1', current: true }] };
    const one = setup(() => Response.json(sessions));
    expect(await one.api.listSessions()).toEqual(sessions);
    const two = setup(() => Response.json({ items: [] }));
    expect(await two.api.listTokens()).toEqual({ items: [] });
    const three = setup(() => Response.json({ items: [], next_cursor: null }));
    expect(await three.api.listUsers()).toEqual({ items: [], next_cursor: null });
  });

  it('records a visit with POST {ref} and lists visits with project and limit (HL1)', async () => {
    const { api, calls } = setup(() => new Response(null, { status: 204 }));
    await api.recordVisit('T-205');
    expect(calls[0]?.url).toBe('http://app.example/api/v1/me/visits');
    expect(calls[0]?.method).toBe('POST');
    expect(calls[0]?.body).toBe('{"ref":"T-205"}');
    expect(calls[0]?.headers.get('X-CSRF-Token')).toBe('csrf-1');
    const visits = { items: [{ ref: 'T-205', visited_at: '2026-12-10T09:00:00Z' }] };
    const list = setup(() => Response.json(visits));
    expect(await list.api.listVisits({ project: 'all', limit: 10 })).toEqual(visits);
    expect(list.calls[0]?.url).toBe('http://app.example/api/v1/me/visits?project=all&limit=10');
  });

  it('sends the role as a merge patch to the user path', async () => {
    const { api, calls } = setup();
    await api.setUserRole('u 2', 'guest');
    expect(calls[0]?.url).toBe('http://app.example/api/v1/admin/users/u%202');
    expect(calls[0]?.method).toBe('PATCH');
    expect(calls[0]?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    expect(calls[0]?.body).toBe('{"role":"guest"}');
  });

  it('sends nothing but a JSON content type and CSRF on a POST with no body', async () => {
    const { api, calls } = setup(() => new Response(null, { status: 204 }));
    await api.request('POST', '/api/v1/me/tokens');
    expect(calls[0]?.body).toBe('');
    expect(calls[0]?.headers.get('X-CSRF-Token')).toBe('csrf-1');
  });

  it('request() lets the caller set If-Match and the media type', async () => {
    const { api, calls } = setup();
    await api.request('PATCH', '/api/v1/me/preferences', {
      body: {},
      ifMatch: '"3"',
      contentType: 'application/json',
    });
    expect(calls[0]?.headers.get('If-Match')).toBe('"3"');
    expect(calls[0]?.headers.get('Content-Type')).toBe('application/json');
  });

  it('throws an ApiError built from the problem document on an error status', async () => {
    const problem = { type: 'x', title: 'Forbidden', status: 403, code: 'step_up_required' };
    const { api } = setup(
      () =>
        new Response(JSON.stringify(problem), {
          status: 403,
          headers: { 'Content-Type': 'application/problem+json' },
        }),
    );
    const error = await api.revokeToken('t1').catch((e: unknown) => e);
    expect(error).toBeInstanceOf(ApiError);
    expect(error).toMatchObject({ kind: 'step_up_required', status: 403 });
  });

  it('calls onUnauthenticated once for concurrent 401s', async () => {
    const { api, onUnauthenticated } = setup(() => new Response('{}', { status: 401 }));
    const results = await Promise.allSettled([api.getMe(), api.listSessions(), api.listTokens()]);
    expect(results.every((r) => r.status === 'rejected')).toBe(true);
    expect(onUnauthenticated).toHaveBeenCalledTimes(1);
    await api.getMe().catch(() => undefined);
    expect(onUnauthenticated).toHaveBeenCalledTimes(1);
  });

  it('calls onOnboardingRequired once for 403 onboarding_required, and not for other 403s', async () => {
    const onOnboardingRequired = vi.fn();
    const problem = (code: string) =>
      new Response(JSON.stringify({ type: 'x', title: 'Forbidden', status: 403, code }), {
        status: 403,
        headers: { 'Content-Type': 'application/problem+json' },
      });
    const other = setup(() => problem('forbidden'), { onOnboardingRequired });
    await other.api.getMe().catch(() => undefined);
    expect(onOnboardingRequired).not.toHaveBeenCalled();
    const { api } = setup(() => problem('onboarding_required'), { onOnboardingRequired });
    const results = await Promise.allSettled([api.getMe(), api.listSessions(), api.listTokens()]);
    expect(results.every((r) => r.status === 'rejected')).toBe(true);
    expect(results[0]).toMatchObject({
      reason: { kind: 'forbidden', code: 'onboarding_required' },
    });
    expect(onOnboardingRequired).toHaveBeenCalledTimes(1);
    await api.getMe().catch(() => undefined);
    expect(onOnboardingRequired).toHaveBeenCalledTimes(1);
  });

  it('lets a network failure through as a thrown error', async () => {
    const api = createAppApi({
      release: 'dev',
      fetch: () => Promise.reject(new TypeError('Failed to fetch')),
    });
    await expect(api.getMe()).rejects.toThrow('Failed to fetch');
  });
});

describe('createUnavailableApi', () => {
  it('fails with a network error unless a method is overridden', async () => {
    const api = createUnavailableApi();
    await expect(api.getMe()).rejects.toMatchObject({ kind: 'network' });
    const mine = createUnavailableApi({ getMe: () => Promise.resolve({} as never) });
    await expect(mine.getMe()).resolves.toEqual({});
  });
});

describe('createAppApi transport failures (M4)', () => {
  const makeApi = (fetchMock: typeof fetch) =>
    createAppApi({ baseUrl: 'http://app.example', release: 'r', fetch: fetchMock });

  it('retries a mutation after a rejected fetch with the same Idempotency-Key', async () => {
    const keys: (string | null)[] = [];
    let attempt = 0;
    const fetchMock = vi.fn((input: Request) => {
      keys.push(input.headers.get('Idempotency-Key'));
      attempt += 1;
      if (attempt === 1) return Promise.reject(new TypeError('Failed to fetch'));
      return Promise.resolve(Response.json({ theme: 'dark' }));
    });
    const api = makeApi(fetchMock as unknown as typeof fetch);
    const client = createAppQueryClient();
    const observer = new MutationObserver(client, {
      retryDelay: 0,
      mutationFn: () => api.savePreferences({ theme: 'dark' }, { idempotencyKey: 'key-9' }),
    });
    await expect(observer.mutate()).resolves.toEqual({ theme: 'dark' });
    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(keys).toEqual(['key-9', 'key-9']);
  });

  it('turns a rejected fetch into a network ApiError', async () => {
    const api = makeApi(() => Promise.reject(new TypeError('Failed to fetch')));
    await expect(api.getMe()).rejects.toMatchObject({ kind: 'network', status: 0 });
  });

  it('keeps an aborted request a cancellation and does not retry it', async () => {
    const controller = new AbortController();
    const fetchMock = vi.fn(() => {
      controller.abort();
      return Promise.reject(new DOMException('aborted', 'AbortError'));
    });
    const api = makeApi(fetchMock);
    const client = createAppQueryClient();
    const observer = new MutationObserver(client, {
      retryDelay: 0,
      mutationFn: () => api.request('POST', '/api/v1/me/tokens', { signal: controller.signal }),
    });
    const error: unknown = await observer.mutate().catch((e: unknown) => e);
    expect(error).not.toBeInstanceOf(ApiError);
    expect((error as Error).name).toBe('AbortError');
    expect(fetchMock).toHaveBeenCalledTimes(1);
  });
});
