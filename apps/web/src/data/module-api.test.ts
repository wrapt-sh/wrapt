import { afterEach, describe, expect, it, vi } from 'vitest';
import { createAppApi } from './api';
import { moduleRequest, setModuleApi } from './module-api';
import { createSessionStore } from './session';

function setup(status = 200) {
  const calls: Request[] = [];
  const fetchMock = vi.fn((input: Request) => {
    calls.push(input);
    return Promise.resolve(
      status === 401
        ? Response.json({ code: 'unauthenticated', status: 401 }, { status })
        : Response.json({}),
    );
  });
  const session = createSessionStore();
  session.getState().setSession({ csrfToken: 'csrf-9', userId: 'u1', role: 'member' });
  const onUnauthenticated = vi.fn();
  setModuleApi(
    createAppApi({
      baseUrl: 'http://app.example',
      release: '2026.10.23',
      session,
      onUnauthenticated,
      fetch: fetchMock as unknown as typeof fetch,
    }),
  );
  return { calls, onUnauthenticated };
}

afterEach(() => {
  setModuleApi(undefined);
});

describe('moduleRequest (SDK transport for modules)', () => {
  it('behaves like a platform request: Harness-Client, CSRF, Idempotency-Key, merge-patch', async () => {
    const { calls } = setup();
    await moduleRequest('PATCH', '/api/v1/tasks/{key}', {
      pathParams: { key: 'T-1' },
      body: { title: 'x' },
    });
    const [call] = calls;
    expect(call?.url).toBe('http://app.example/api/v1/tasks/T-1');
    expect(call?.headers.get('Harness-Client')).toBe('web/2026.10.23');
    expect(call?.headers.get('X-CSRF-Token')).toBe('csrf-9');
    expect(call?.headers.get('Idempotency-Key')).toMatch(/^[0-9A-HJKMNP-TV-Z]{26}$/);
    expect(call?.headers.get('Content-Type')).toBe('application/merge-patch+json');
    expect(call?.headers.has('If-Match')).toBe(false);
  });

  it('sends no CSRF token or Idempotency-Key on a read', async () => {
    const { calls } = setup();
    await moduleRequest('GET', '/api/v1/tasks');
    expect(calls[0]?.headers.get('X-CSRF-Token')).toBeNull();
    expect(calls[0]?.headers.get('Idempotency-Key')).toBeNull();
  });

  it('reports a 401 through the shell callback, once', async () => {
    const { onUnauthenticated } = setup(401);
    await moduleRequest('GET', '/api/v1/tasks');
    await moduleRequest('GET', '/api/v1/tasks');
    expect(onUnauthenticated).toHaveBeenCalledTimes(1);
  });
});
