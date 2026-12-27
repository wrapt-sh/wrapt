import { http, HttpResponse, type HttpHandler } from 'msw';
import type { ProviderView } from '@/shell/setup/panel-api';
import type { SetupStep } from '@/shell/setup/api';
import {
  MOCK_LINKABLE,
  MOCK_PASSWORD,
  type LinkableProvider,
  type SignupRequestView,
} from './account-admin-fixtures';
import { initialSessions, MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  etag,
  expectedVersion,
  jsonBody,
  problem,
  roleOf,
  versionConflict,
  type Authed,
} from './http';
import { mockAuthScenario, mockLocalMode } from './auth';
import { mockState } from './state';

/**
 * The handlers behind My account (`/me/password`, `/me/sign-in-methods`), Admin > Sign-in (one
 * provider, create, secret, the requests to join), the Users row action "Create reset link" and
 * the Instance checklist's Dismiss and Reopen (ADR-0120, OS6g-2). Stateful through
 * `mockState.account` and `mockState.setup`. Every sensitive write answers `step_up_required`
 * while `mockState.stepUpRequired` is on (ADR-0009), as the server does without a recent sign-in.
 */

const noStore = { 'Cache-Control': 'no-store' };

const stepUp = () =>
  problem(403, 'step_up_required', 'Confirm it is you', {
    detail: 'Sign in again to change how you sign in.',
  });

/** A signed-in, CSRF-checked caller who has a recent sign-in, or the refusal. */
function fresh(request: Request): Authed | Response {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  return mockState.stepUpRequired ? stepUp() : auth;
}

/** The same for an admin. */
function freshAdmin(request: Request): Authed | Response {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  if (roleOf(auth) !== 'admin') return problem(403, 'forbidden');
  return mockState.stepUpRequired ? stepUp() : auth;
}

function admin(request?: Request): Authed | Response {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? auth : problem(403, 'forbidden');
}

const validation = (title: string, errors: { pointer: string; code: string }[]) =>
  problem(422, 'validation_failed', title, { errors });

// ---------------------------------------------------------------- My account

const COMMON_PASSWORDS: readonly string[] = ['passwordpassword', '123456789012', 'qwertyuiopas'];

/** The server's policy as one code (ADR-0120 section 3), or nothing when the password is fine. */
function policyCode(password: string, email: string): string | undefined {
  if (password.length < 12) return 'password_too_short';
  if (password.length > 256) return 'password_too_long';
  if (COMMON_PASSWORDS.includes(password.toLowerCase())) return 'password_too_common';
  const name = (email.split('@')[0] ?? '').toLowerCase();
  if (name.length >= 3 && password.toLowerCase().includes(name)) return 'password_contains_email';
  return undefined;
}

/**
 * What a person can still sign in with: the password (when on and set), each linked identity,
 * a registered passkey while the passkey method is on, and the email link while it is on (the
 * server's `409 last_sign_in_method` counts the same ways; OS6g-4).
 */
const usableMethods = () => {
  const { account, passkeys } = mockState;
  const emailLink = ['link', 'all-link'].includes(mockAuthScenario());
  return (
    (account.passwordEnabled && account.passwordSet ? 1 : 0) +
    account.identities.length +
    (passkeys.enabled && passkeys.items.length > 0 ? 1 : 0) +
    (emailLink ? 1 : 0)
  );
};

const methodsView = () => {
  const { account } = mockState;
  return {
    password: {
      enabled: account.passwordEnabled,
      set: account.passwordSet,
      changed_at: account.passwordChangedAt,
    },
    identities: account.identities.map((i) => ({
      id: i.id,
      provider_name: i.provider_name,
      preset: i.preset ?? null,
      linked_at: i.linked_at,
      last_login_at: i.last_login_at ?? null,
    })),
    linkable: MOCK_LINKABLE.filter((l) => !account.identities.some((i) => i.slug === l.slug)),
  };
};

const accountHandlers: HttpHandler[] = [
  http.get('/api/v1/me/password', () => {
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const { account } = mockState;
    return HttpResponse.json(
      { set: account.passwordSet, changed_at: account.passwordChangedAt },
      { headers: noStore },
    );
  }),

  http.post('/api/v1/me/password\\:change', async ({ request }) => {
    const auth = fresh(request);
    if (auth instanceof Response) return auth;
    // OV1b plan D8: the local owner's first password goes through `account:create`.
    if (mockLocalMode()) return problem(409, 'account_required', 'Create your account first');
    if (!mockState.account.passwordEnabled) return problem(404, 'not_found');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const { account } = mockState;
    const current = body['current_password'];
    const next = body['new_password'];
    const errors: { pointer: string; code: string }[] = [];
    if (account.passwordSet && (typeof current !== 'string' || current !== MOCK_PASSWORD))
      errors.push({ pointer: '/current_password', code: 'incorrect' });
    const code = typeof next === 'string' ? policyCode(next, auth.user.user.email) : 'required';
    if (code !== undefined) errors.push({ pointer: '/new_password', code });
    if (errors.length > 0) return validation('Invalid password', errors);
    account.passwordSet = true;
    account.passwordChangedAt = new Date().toISOString();
    // A change signs the other sessions out; this one stays.
    const sessions =
      mockState.sessions.length === 0
        ? initialSessions(auth.session.sessionId)
        : mockState.sessions;
    mockState.sessions = sessions.filter((s) => s.current);
    return new HttpResponse(null, { status: 204 });
  }),

  // OV1b plan D8: turns the local owner's no-account Wrapt into one with an account. Only the local
  // owner (404 otherwise), with a recent sign-in (403 step_up_required). The new session changes
  // the CSRF token on the real server; the mock keeps the token, the page still reads bootstrap.
  http.post('/api/v1/me/account\\:create', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (!mockLocalMode() || roleOf(auth) !== 'admin') return problem(404, 'not_found');
    if (mockState.stepUpRequired) return stepUp();
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const email = typeof body['email'] === 'string' ? body['email'].trim().toLowerCase() : '';
    const password = body['password'];
    const errors: { pointer: string; code: string }[] = [];
    if (!/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(email))
      errors.push({ pointer: '/email', code: 'invalid' });
    const code = typeof password === 'string' ? policyCode(password, email) : 'required';
    if (code !== undefined) errors.push({ pointer: '/password', code });
    if (errors.length > 0) return validation('Invalid account', errors);
    if (MOCK_USERS.some((u) => u.user.email === email))
      return problem(409, 'conflict', 'That address is in use', {
        errors: [
          {
            pointer: '/email',
            code: 'email_unavailable',
            message: 'this address is already in use',
          },
        ],
      });
    const { account } = mockState;
    account.passwordEnabled = true;
    account.passwordSet = true;
    account.passwordChangedAt = new Date().toISOString();
    mockState.setup.accountCreated = true;
    return new HttpResponse(null, { status: 204 });
  }),

  http.get('/api/v1/me/sign-in-methods', () => {
    const auth = authenticate();
    return auth instanceof Response ? auth : HttpResponse.json(methodsView(), { headers: noStore });
  }),

  http.delete('/api/v1/me/sign-in-methods/:id', ({ request, params }) => {
    const auth = fresh(request);
    if (auth instanceof Response) return auth;
    const { account } = mockState;
    const found = account.identities.find((i) => i.id === params['id']);
    if (!found) return problem(404, 'not_found');
    if (usableMethods() <= 1)
      return problem(409, 'conflict', 'This is your only way to sign in', {
        reason: 'last_sign_in_method',
      });
    account.identities = account.identities.filter((i) => i.id !== found.id);
    return new HttpResponse(null, { status: 204 });
  }),

  // The real answer is the provider's authorization URL, to which the browser goes and from which
  // the callback comes back to `/settings/account?linked=1`. The mock links at once and answers
  // with that last address, so mock mode shows the result without a provider.
  http.post('/api/v1/me/sign-in-methods/:slug\\:link', ({ request, params }) => {
    const auth = fresh(request);
    if (auth instanceof Response) return auth;
    const { account } = mockState;
    const slug = String(params['slug']);
    const provider: LinkableProvider | undefined = MOCK_LINKABLE.find(
      (l) => l.slug === slug && !account.identities.some((i) => i.slug === l.slug),
    );
    if (!provider) return problem(404, 'not_found');
    account.identities = [
      ...account.identities,
      {
        id:
          slug === 'google'
            ? 'google'
            : `0195f000-0000-7000-8004-${String(account.identities.length + 1).padStart(12, '0')}`,
        slug,
        provider_name: provider.display_name,
        preset: provider.preset ?? null,
        linked_at: new Date().toISOString(),
        last_login_at: null,
      },
    ];
    return HttpResponse.json({ start_url: '/settings/account?linked=1' }, { headers: noStore });
  }),

  // ------------------------------------------------------------ Admin > Users: reset link
  http.post('/api/v1/admin/users/:id/password-reset-link', ({ request, params }) => {
    const auth = freshAdmin(request);
    if (auth instanceof Response) return auth;
    const user = mockState.users.find((u) => u.id === params['id']);
    if (!user || !mockState.account.passwordEnabled) return problem(404, 'not_found');
    return HttpResponse.json(
      {
        url: `${new URL(request.url).origin}/reset#token=mock-reset-token-example`,
        expires_at: new Date(Date.now() + 24 * 3_600_000 - 1000).toISOString(),
      },
      { headers: noStore },
    );
  }),
];

// ---------------------------------------------------------------- Admin > Sign-in: providers

const SLUG = /^[a-z0-9](?:[a-z0-9-]{0,38}[a-z0-9])?$/;
const RESERVED_SLUGS: readonly string[] = ['google', 'password'];
let providerCounter = 0;

const providerBody = (provider: ProviderView, status = 200) =>
  HttpResponse.json(provider, { status, headers: { ...noStore, ...etag(provider.revision) } });

/** `https`, or `http` on a loopback host (ADR-0120 section 2). */
function issuerProblem(issuer: unknown): boolean {
  if (typeof issuer !== 'string') return true;
  try {
    const url = new URL(issuer);
    const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(url.hostname);
    const scheme = url.protocol === 'https:' || (url.protocol === 'http:' && loopback);
    return !scheme || url.username !== '' || url.search !== '' || url.hash !== '';
  } catch {
    return true;
  }
}

const strings = (value: unknown): string[] | undefined =>
  Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : undefined;

/** What the provider test answers: all four checks pass, or discovery fails and the rest are skipped. */
function testResult(issuer: string, redirect: string | null) {
  let host = '';
  try {
    host = new URL(issuer).hostname;
  } catch {
    host = '';
  }
  const good = host.endsWith('.example') || host === 'accounts.google.com';
  const ids = ['discovery', 'issuer', 'endpoints', 'jwks'] as const;
  return {
    ok: good,
    issuer_url: issuer,
    redirect_uri: redirect,
    checks: ids.map((id, i) =>
      good
        ? { id, status: 'pass' }
        : i === 0
          ? { id, status: 'fail', code: 'unreachable' }
          : { id, status: 'skipped' },
    ),
  };
}

const providerHandlers: HttpHandler[] = [
  // OS6g-3: a configured provider by id, or a draft by issuer. No secret goes in, and nothing is stored.
  http.post('/api/v1/admin/auth-providers\\:test', async ({ request }) => {
    const auth = freshAdmin(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const origin = new URL(request.url).origin;
    const callback = (slug: string) =>
      slug === 'google' ? `${origin}/auth/callback` : `${origin}/auth/oidc/${slug}/callback`;
    const id = body['provider_id'];
    const issuer = body['issuer_url'];
    if ((id === undefined) === (issuer === undefined))
      return validation('Invalid test', [{ pointer: '/provider_id', code: 'invalid' }]);
    if (id !== undefined) {
      const provider = mockState.setup.providers.find((p) => p.id === id);
      if (!provider || provider.kind === 'password') return problem(404, 'not_found');
      const address = provider.issuer_url ?? 'https://accounts.google.com';
      return HttpResponse.json(testResult(address, callback(provider.slug)), { headers: noStore });
    }
    if (typeof issuer !== 'string' || issuerProblem(issuer))
      return validation('Invalid issuer', [{ pointer: '/issuer_url', code: 'invalid' }]);
    const slug = body['slug'];
    if (slug !== undefined && (typeof slug !== 'string' || !SLUG.test(slug)))
      return validation('Invalid slug', [{ pointer: '/slug', code: 'invalid' }]);
    return HttpResponse.json(testResult(issuer, slug === undefined ? null : callback(slug)), {
      headers: noStore,
    });
  }),

  http.get('/api/v1/admin/auth-providers/:id', ({ params }) => {
    const denied = admin();
    if (denied instanceof Response) return denied;
    const provider = mockState.setup.providers.find((p) => p.id === params['id']);
    return provider ? providerBody(provider) : problem(404, 'not_found');
  }),

  http.post('/api/v1/admin/auth-providers', async ({ request }) => {
    const auth = freshAdmin(request);
    if (auth instanceof Response) return auth;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const slug = body['slug'];
    const name = body['display_name'];
    const client = body['client_id'];
    const errors: { pointer: string; code: string }[] = [];
    const preset = body['preset'];
    if (preset !== undefined && preset !== null && preset !== 'google')
      errors.push({ pointer: '/preset', code: 'invalid' });
    // The Google preset has the slug `google` and nothing else may use it (as the server does).
    const slugOk =
      typeof slug === 'string' &&
      SLUG.test(slug) &&
      (preset === 'google' ? slug === 'google' : !RESERVED_SLUGS.includes(slug));
    if (!slugOk) errors.push({ pointer: '/slug', code: 'invalid' });
    if (typeof name !== 'string' || name.trim() === '' || name.length > 100)
      errors.push({ pointer: '/display_name', code: 'length' });
    if (typeof client !== 'string' || client.trim() === '')
      errors.push({ pointer: '/client_id', code: 'required' });
    if (issuerProblem(body['issuer_url'])) errors.push({ pointer: '/issuer_url', code: 'invalid' });
    if (errors.length > 0) return validation('Invalid provider', errors);
    if (mockState.setup.providers.some((p) => p.slug === slug))
      return problem(409, 'conflict', 'That provider exists', { reason: 'provider_exists' });
    providerCounter += 1;
    const now = new Date().toISOString();
    const provider: ProviderView = {
      id: `0195f000-0000-7000-8001-${String(providerCounter).padStart(12, '0')}`,
      slug: slug as string,
      kind: 'oidc',
      display_name: (name as string).trim(),
      display_order: typeof body['display_order'] === 'number' ? body['display_order'] : 100,
      enabled: false,
      has_secret: false,
      credential_source: 'database',
      client_id: client as string,
      issuer_url: body['issuer_url'] as string,
      preset: preset === 'google' ? 'google' : null,
      revision: 1,
      scopes: strings(body['scopes']) ?? ['openid', 'email', 'profile'],
      trusted_for_email: body['trusted_for_email'] === true,
      created_at: now,
      updated_at: now,
    };
    mockState.setup.providers = [...mockState.setup.providers, provider];
    return providerBody(provider, 201);
  }),

  http.patch('/api/v1/admin/auth-providers/:id', async ({ request, params }) => {
    const auth = freshAdmin(request);
    if (auth instanceof Response) return auth;
    const provider = mockState.setup.providers.find((p) => p.id === params['id']);
    if (!provider) return problem(404, 'not_found');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected === undefined) return problem(428, 'precondition_required');
    if (expected !== provider.revision) return versionConflict({ version: provider.revision });
    const issuer = body['issuer_url'];
    if (issuer !== undefined && issuer !== null && issuer !== provider.issuer_url)
      return problem(409, 'conflict', 'The issuer cannot change', {
        reason: 'issuer_immutable',
      });
    const client = body['client_id'];
    if (provider.credential_source === 'config' && typeof client === 'string')
      return problem(409, 'conflict', 'Managed by configuration', {
        reason: 'managed_by_configuration',
      });
    if (typeof body['display_name'] === 'string') provider.display_name = body['display_name'];
    if (typeof body['display_order'] === 'number') provider.display_order = body['display_order'];
    if (typeof client === 'string') provider.client_id = client;
    const scopes = strings(body['scopes']);
    if (scopes) provider.scopes = scopes;
    if (typeof body['trusted_for_email'] === 'boolean')
      provider.trusted_for_email = body['trusted_for_email'];
    provider.revision += 1;
    provider.updated_at = new Date().toISOString();
    return providerBody(provider);
  }),

  // Write-only: the secret goes in, `has_secret` comes out, nothing is kept or echoed.
  http.post('/api/v1/admin/auth-providers/:id\\:setSecret', async ({ request, params }) => {
    const auth = freshAdmin(request);
    if (auth instanceof Response) return auth;
    const provider = mockState.setup.providers.find((p) => p.id === params['id']);
    if (!provider) return problem(404, 'not_found');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected === undefined) return problem(428, 'precondition_required');
    if (expected !== provider.revision) return versionConflict({ version: provider.revision });
    if (provider.credential_source === 'config')
      return problem(409, 'conflict', 'Managed by configuration', {
        reason: 'managed_by_configuration',
      });
    const secret = body['secret'];
    if (typeof secret !== 'string' || secret === '' || secret.length > 4096)
      return validation('Invalid secret', [{ pointer: '/secret', code: 'length' }]);
    provider.has_secret = true;
    provider.revision += 1;
    provider.updated_at = new Date().toISOString();
    return providerBody(provider);
  }),
];

// ---------------------------------------------------------------- Admin > Sign-in: requests

const DECISION_ROLES: readonly string[] = ['member', 'guest', 'admin'];
const STATUSES: readonly string[] = ['unconfirmed', 'pending', 'approved', 'denied'];

const requestById = (id: unknown): SignupRequestView | undefined =>
  mockState.account.signupRequests.find((r) => r.id === id);

const requestHandlers: HttpHandler[] = [
  http.get('/api/v1/admin/signup-requests', ({ request }) => {
    const denied = admin();
    if (denied instanceof Response) return denied;
    const status = new URL(request.url).searchParams.get('status');
    if (status !== null && !STATUSES.includes(status))
      return problem(400, 'invalid_query', 'Invalid status');
    const params = new URL(request.url).searchParams;
    const limit = Number(params.get('limit') ?? 50);
    // The cursor is the offset of the next row, as text.
    const start = Number(params.get('cursor') ?? 0);
    const badLimit = !Number.isInteger(limit) || limit < 1 || limit > 200;
    if (badLimit || !Number.isInteger(start) || start < 0)
      return problem(400, 'invalid_query', 'Invalid limit or cursor');
    const matching = mockState.account.signupRequests
      .filter((r) => status === null || r.status === status)
      .sort((a, b) => b.requested_at.localeCompare(a.requested_at));
    const items = matching.slice(start, start + limit);
    const next = start + limit < matching.length ? String(start + limit) : null;
    return HttpResponse.json({ items, next_cursor: next }, { headers: noStore });
  }),

  http.post('/api/v1/admin/signup-requests/:id\\:approve', async ({ request, params }) => {
    const auth = freshAdmin(request);
    if (auth instanceof Response) return auth;
    const found = requestById(params['id']);
    if (!found) return problem(404, 'not_found');
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const role = body['role'];
    if (typeof role !== 'string' || !DECISION_ROLES.includes(role))
      return validation('Invalid role', [{ pointer: '/role', code: 'enum' }]);
    if (found.status !== 'pending') return problem(409, 'conflict', 'Already decided');
    const userId = `0195f000-0000-7000-8003-${found.id.slice(-12)}`;
    // The user holds the address once approved, so the request no longer shows it.
    const decided: Partial<SignupRequestView> = {
      status: 'approved',
      role: role as NonNullable<SignupRequestView['role']>,
      email: null,
      decided_at: new Date().toISOString(),
      decided_by: auth.user.user.id,
      user_id: userId,
    };
    Object.assign(found, decided);
    return HttpResponse.json(
      { id: found.id, role, status: 'approved', user_id: userId },
      { headers: noStore },
    );
  }),

  http.post('/api/v1/admin/signup-requests/:id\\:deny', ({ request, params }) => {
    const auth = freshAdmin(request);
    if (auth instanceof Response) return auth;
    const found = requestById(params['id']);
    if (!found) return problem(404, 'not_found');
    if (found.status !== 'pending') return problem(409, 'conflict', 'Already decided');
    found.status = 'denied';
    found.decided_at = new Date().toISOString();
    found.decided_by = auth.user.user.id;
    return new HttpResponse(null, { status: 204 });
  }),
];

// ---------------------------------------------------------------- Admin > Instance: steps

function changeStep(request: Request, id: unknown, state: 'dismissed' | 'todo'): Response {
  const auth = admin(request);
  if (auth instanceof Response) return auth;
  const step: SetupStep | undefined = mockState.setup.steps.find((s) => s.id === id);
  if (!step) return problem(404, 'not_found');
  if (state === 'dismissed' && step.required)
    return problem(409, 'conflict', 'A required step cannot be dismissed');
  // A finished step stays finished; only an open or dismissed one moves.
  if (step.state !== 'done') step.state = state;
  return HttpResponse.json(step, { headers: noStore });
}

const stepHandlers: HttpHandler[] = [
  http.post('/api/v1/admin/instance/steps/:id\\:dismiss', ({ request, params }) =>
    changeStep(request, params['id'], 'dismissed'),
  ),
  http.post('/api/v1/admin/instance/steps/:id\\:reopen', ({ request, params }) =>
    changeStep(request, params['id'], 'todo'),
  ),
];

export const accountAdminHandlers: HttpHandler[] = [
  ...accountHandlers,
  ...providerHandlers,
  ...requestHandlers,
  ...stepHandlers,
];
