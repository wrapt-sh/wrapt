import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { createAppApi } from '@/data/api';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createHttpSearchProvider } from '@/shell/search/http-search';
import { createSessionStore } from '@/data/session';
import { MOCK_USERS } from './fixtures';
import { handlers } from './handlers';
import { resetMockTasks } from './tasks';
import { resetMockFiles } from './files';
import {
  defaultPreferences,
  endMockSession,
  mockState,
  resetMockState,
  startMockSession,
} from './state';

const BASE = 'http://localhost:3000';
const idOf = (index: number): string => {
  const found = MOCK_USERS[index];
  if (!found) throw new Error('fixture user missing');
  return found.user.id;
};
const maya = idOf(0);
const tom = idOf(1);
const only = <T>(value: T | undefined): T => {
  if (value === undefined) throw new Error('expected a value');
  return value;
};

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  resetMockTasks();
  resetMockFiles();
});
afterEach(() => {
  endMockSession();
});

function signedIn(userId: string) {
  const mock = startMockSession(userId);
  const store = createSessionStore();
  store.getState().setSession({ csrfToken: mock.csrfToken, userId, role: 'admin' });
  mockState.sessions = [];
  return { mock, api: createAppApi({ baseUrl: BASE, release: 'dev', session: store }), store };
}

describe('mock sign-in and sign-out (D22)', () => {
  it('answers bootstrap with a 401 problem and no session', async () => {
    const response = await fetch(`${BASE}/api/v1/bootstrap`);
    expect(response.status).toBe(401);
    expect(response.headers.get('Content-Type')).toContain('application/problem+json');
    expect(await response.json()).toMatchObject({ code: 'unauthenticated' });
  });

  it('POST /auth/password/sign-in starts a session in sessionStorage with a rotated CSRF token', async () => {
    const post = (email: string) =>
      fetch(`${BASE}/auth/password/sign-in`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          email,
          password: 'mock-password-example',
          return: '/settings/sessions',
        }),
      });
    const first = await post('maya@wrapt.example');
    expect(await first.json()).toEqual({ redirect: '/settings/sessions' });
    const stored1 = sessionStorage.getItem('wrapt.mock.session');
    expect(stored1).toContain(maya);
    await post('maya@wrapt.example');
    expect(sessionStorage.getItem('wrapt.mock.session')).not.toBe(stored1);
    const api = createAppApi({ baseUrl: BASE, release: 'dev' });
    expect((await api.getBootstrap()).user.display_name).toBe('Maya Lind');
  });

  it('refuses an unknown email and a wrong password, and an open-redirect return path', async () => {
    const send = (body: Record<string, string>) =>
      fetch(`${BASE}/auth/password/sign-in`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(body),
      });
    const bad = await send({ email: 'nobody@wrapt.example', password: 'mock-password-example' });
    expect(bad.status).toBe(401);
    const wrong = await send({ email: 'tom@wrapt.example', password: 'wrong-password-example' });
    expect(wrong.status).toBe(401);
    expect(sessionStorage.getItem('wrapt.mock.session')).toBeNull();
    const redirect = await send({
      email: 'tom@wrapt.example',
      password: 'mock-password-example',
      return: '//evil.example',
    });
    expect(await redirect.json()).toEqual({ redirect: '/' });
    expect(sessionStorage.getItem('wrapt.mock.session')).toContain(tom);
  });

  it('POST /auth/logout needs the CSRF token, then clears the session', async () => {
    const { mock } = signedIn(maya);
    expect((await fetch(`${BASE}/auth/logout`, { method: 'POST' })).status).toBe(403);
    expect(sessionStorage.getItem('wrapt.mock.session')).not.toBeNull();
    const ok = await fetch(`${BASE}/auth/logout`, {
      method: 'POST',
      headers: { 'X-CSRF-Token': mock.csrfToken },
    });
    expect(ok.status).toBe(204);
    expect(sessionStorage.getItem('wrapt.mock.session')).toBeNull();
    expect((await fetch(`${BASE}/api/v1/bootstrap`)).status).toBe(401);
  });
});

describe('bootstrap and me', () => {
  it('returns the signed-in user with no-store, the release and the modules', async () => {
    const { api, mock } = signedIn(maya);
    const response = await fetch(`${BASE}/api/v1/bootstrap`);
    expect(response.headers.get('Cache-Control')).toBe('no-store');
    const bootstrap = await api.getBootstrap();
    expect(bootstrap).toMatchObject({
      role: 'admin',
      csrf_token: mock.csrfToken,
      modules: [
        'tasks',
        'notes',
        'boards',
        'threads',
        'loops',
        'meetings',
        'web',
        'product',
        'revenue',
        'ab',
        'crm',
        'campaigns',
      ],
      features: [
        'tasks.enabled',
        'notes.enabled',
        'boards.enabled',
        'threads.enabled',
        'loops.enabled',
        'meetings.enabled',
        'crm.enabled',
        'web.enabled',
        'product.enabled',
        'ab.enabled',
        'campaigns.enabled',
      ],
      release: { version: '2026.10.23+mock', min_client_version: '2026.10.01' },
      environment: { name: 'development', data_mode: 'sample' },
    });
    const me = await fetch(`${BASE}/api/v1/me`);
    expect(me.headers.get('Cache-Control')).toBe('no-store');
  });
});

describe('CSRF on unsafe methods', () => {
  it('refuses a missing or wrong token with 403 forbidden', async () => {
    signedIn(maya);
    for (const token of [undefined, 'wrong']) {
      const response = await fetch(`${BASE}/api/v1/me/tokens`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          ...(token ? { 'X-CSRF-Token': token } : {}),
        },
        body: JSON.stringify({ name: 'x' }),
      });
      expect(response.status).toBe(403);
      expect(await response.json()).toMatchObject({ code: 'forbidden' });
    }
  });
});

describe('sessions, tokens, preferences', () => {
  it('lists sessions as { items } with one current, and revokes another', async () => {
    const { api } = signedIn(maya);
    const list = await api.listSessions();
    expect(list.items.filter((s) => s.current)).toHaveLength(1);
    const other = only(list.items.find((s) => !s.current));
    await api.revokeSession(other.id);
    expect((await api.listSessions()).items).toHaveLength(1);
    await expect(api.revokeSession(other.id)).rejects.toMatchObject({ kind: 'not_found' });
  });

  it('revoking the current session ends the mock session', async () => {
    const { api } = signedIn(maya);
    const current = only((await api.listSessions()).items.find((s) => s.current));
    await api.revokeSession(current.id);
    await expect(api.getMe()).rejects.toMatchObject({ kind: 'unauthenticated' });
  });

  it('creates a token (secret shown once), validates it, and revokes it', async () => {
    const { api } = signedIn(maya);
    const created = await api.createToken({ name: 'ci', expires_in_days: 30 });
    expect(created.token).toMatch(/^hpat_mock_/);
    const listed = (await api.listTokens()).items;
    expect(listed.find((t) => t.id === created.id)).not.toHaveProperty('token');
    await expect(api.createToken({ name: '' })).rejects.toMatchObject({ kind: 'validation' });
    await expect(api.createToken({ name: 'x', expires_in_days: 366 })).rejects.toMatchObject({
      kind: 'validation',
    });
    await api.revokeToken(created.id);
    expect((await api.listTokens()).items.some((t) => t.id === created.id)).toBe(false);
  });

  it('saves preferences and bootstrap returns them', async () => {
    const { api } = signedIn(maya);
    const saved = await api.savePreferences({ theme: 'dark' });
    expect(saved).toEqual(defaultPreferences({ theme: 'dark', version: 2 }));
    expect((await api.getBootstrap()).preferences).toEqual(saved);
    await expect(api.savePreferences({ theme: 'neon' as never })).rejects.toMatchObject({
      kind: 'validation',
    });
  });

  it.each(['review.apply_failed', 'tasks.assigned', 'tasks.suggested', 'tasks.overdue'])(
    'accepts registered notification types and digest choices (%s) @SHL-FR-71',
    async (type) => {
      const { api } = signedIn(maya);
      const saved = await api.savePreferences({
        notifications: { [type]: { email_digest: false } },
      });
      expect(saved.notifications[type]).toEqual({ email_digest: false });
    },
  );

  it.each(['tasks.gone', 'made_up'])(
    'rejects unknown notification keys with the server field error (%s) @SHL-FR-71',
    async (type) => {
      const { api } = signedIn(maya);
      const before = structuredClone(mockState.preferences);
      await expect(
        api.savePreferences({
          notifications: { assignment: { email_digest: true }, [type]: { email_immediate: false } },
        }),
      ).rejects.toMatchObject({
        status: 422,
        code: 'validation_failed',
        problem: {
          errors: [{ pointer: `/notifications/${type}`, code: 'unknown' }],
        },
      });
      expect(mockState.preferences).toEqual(before);
    },
  );

  it('answers step_up_required for token create/revoke and role change while the toggle is on', async () => {
    const { api } = signedIn(maya);
    const token = only((await api.listTokens()).items[0]);
    mockState.stepUpRequired = true;
    await expect(api.createToken({ name: 'x' })).rejects.toMatchObject({
      kind: 'step_up_required',
    });
    await expect(api.revokeToken(token.id)).rejects.toMatchObject({ kind: 'step_up_required' });
    await expect(api.setUserRole(tom, 'admin')).rejects.toMatchObject({ kind: 'step_up_required' });
    mockState.stepUpRequired = false;
    await expect(api.setUserRole(tom, 'admin')).resolves.toMatchObject({ role: 'admin' });
  });
});

describe('admin users', () => {
  it('lists users for an admin and forbids a member', async () => {
    const admin = signedIn(maya);
    expect((await admin.api.listUsers()).items.map((u) => u.email)).toEqual([
      'maya@wrapt.example',
      'tom@wrapt.example',
      'gwen@wrapt.example',
      'ines@wrapt.example',
      'omar@wrapt.example',
      'lena@wrapt.example',
      'tomasz@wrapt.example',
      'priya.rao@wrapt.example',
    ]);
    const member = signedIn(tom);
    await expect(member.api.listUsers()).rejects.toMatchObject({ kind: 'forbidden' });
  });

  it('answers 409 conflict for the last admin', async () => {
    const { api } = signedIn(maya);
    await expect(api.setUserRole(maya, 'member')).rejects.toMatchObject({ kind: 'conflict' });
    await api.setUserRole(tom, 'admin');
    await expect(api.setUserRole(maya, 'member')).resolves.toMatchObject({ role: 'member' });
  });
});

describe('GET /api/v1/refs/{ref} (D25)', () => {
  it('answers every state the shell mock covers, through the HTTP resolver', async () => {
    const { api } = signedIn(maya);
    const refs = createHttpRefResolver(api);
    expect(await refs.resolve('T-205')).toMatchObject({ state: 'active', url: '/tasks/T-205' });
    expect(await refs.resolve('T-12')).toMatchObject({ state: 'deleted', title: null });
    expect(await refs.resolve('C-912')).toMatchObject({ state: 'merged', canonical_ref: 'C-7' });
    expect(await refs.resolve('T-9999')).toMatchObject({ state: 'unavailable' });
  });

  it('shows a gated entity as restricted to a member without the data class', async () => {
    const { api } = signedIn(tom);
    expect(await createHttpRefResolver(api).resolve('C-41')).toMatchObject({
      state: 'restricted',
      title: null,
    });
  });

  it('is a 401 without a session', async () => {
    endMockSession();
    const api = createAppApi({ baseUrl: BASE, release: 'dev' });
    await expect(createHttpRefResolver(api).resolve('T-205')).rejects.toMatchObject({
      status: 401,
    });
  });
});

describe('GET /api/v1/search (D16)', () => {
  it('answers grouped hits over the shell mock, through the HTTP provider', async () => {
    const { api } = signedIn(maya);
    const { groups } = await createHttpSearchProvider(api).search('pricing', {
      limit: 5,
      kinds: ['task'],
    });
    expect(groups.map((g) => g.kind)).toEqual(['task']);
    expect(groups[0]?.items.length).toBeGreaterThan(0);
    expect(groups[0]?.items[0]?.highlights.title.length).toBeGreaterThan(0);
  });

  it('is built from the raw response: no-store, no next_cursor, not truncated', async () => {
    const { mock } = signedIn(maya);
    const response = await fetch(`${BASE}/api/v1/search?q=pricing&group=kind`, {
      headers: { 'X-CSRF-Token': mock.csrfToken },
    });
    expect(response.headers.get('Cache-Control')).toBe('no-store');
    expect(await response.json()).toMatchObject({ next_cursor: null, truncated: false });
  });

  it('drops hits of a data class the member lacks', async () => {
    const all = await createHttpSearchProvider(signedIn(maya).api).search('', {});
    expect(all.groups).toEqual([]);
    const q = 'acme';
    const admin = await createHttpSearchProvider(signedIn(maya).api).search(q, { limit: 50 });
    const member = await createHttpSearchProvider(signedIn(tom).api).search(q, { limit: 50 });
    const count = (r: typeof admin) => r.groups.reduce((n, g) => n + g.items.length, 0);
    expect(count(member)).toBeLessThanOrEqual(count(admin));
  });

  it('is a 401 without a session', async () => {
    endMockSession();
    const api = createAppApi({ baseUrl: BASE, release: 'dev' });
    await expect(createHttpSearchProvider(api).search('pricing')).rejects.toMatchObject({
      status: 401,
    });
  });
});
