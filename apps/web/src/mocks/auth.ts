import type { AuthOptions } from '@/shell/onboarding/public/auth-api';
import type { InvitePreviewWithMethods } from '@/shell/onboarding/public/invite-api';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { LOCAL_SCENARIOS, MOCK_AUTH_KEY } from './auth-scenario';
import { MOCK_USERS } from './fixtures';
import { object } from './http';
import { applyPasskeyScenario, passkeyAdvertised } from './passkeys';
import { mockInstanceName } from './setup';
import { MOCK_PRESETS } from './setup-fixtures';
import { mockState, startMockSession } from './state';

/**
 * The unauthenticated `/auth/*` endpoints the public pages call (ADR-0120, OS6g): the sign-in
 * options, password sign-in and reset, sign-up, the first administrator and joining an invite
 * with a password. Which methods the instance offers is the scenario stored in
 * `localStorage['wrapt.mock.auth']` (the visual specs set it; the default offers everything).
 */
export { MOCK_AUTH_KEY, mockSingleUser } from './auth-scenario';

/**
 * - `link`: only the emailed sign-in link.
 * - `all-link`: as `all`, with the emailed link as well.
 * - `all` (default): Google, Acme SSO and password; sign-up by company domain, emailed.
 * - `google`: Google only, invite-only.
 * - `none`: no way to sign in.
 * - `setup-first`: setup pending, no administrator yet.
 * - `wizard`: setup pending with an administrator; Maya Lind lands in setup.
 * - `setup-local` (OV1b): a fresh instance opened on the computer it runs on: `local` is true, so
 *   setup needs no code and "Just me, on this computer" creates the local owner.
 * - `setup-remote` (OV1b): a fresh instance opened from another computer: `local` is false and
 *   the setup code (any `wsetup_` text but `expired-token-example`) is asked first.
 * - `local-owner` (OV1b): an instance in local mode opened on this computer: `/login` signs the
 *   owner in at once (`local_sign_in`).
 * - `wizard-local` (OV1b): as `local-owner` while setup is still pending, after "Just me, on this
 *   computer" created the owner: `/login` signs the owner in at once and setup holds them.
 */
export type MockAuthScenario =
  | 'all'
  | 'all-link'
  | 'link'
  | 'google'
  | 'none'
  | 'setup-first'
  | 'wizard'
  | 'setup-local'
  | 'setup-remote'
  | 'local-owner'
  | 'wizard-local';

const SCENARIOS: readonly string[] = [
  'google',
  'none',
  'setup-first',
  'wizard',
  'link',
  'all-link',
  'setup-local',
  'setup-remote',
  'local-owner',
  'wizard-local',
];

/** The scenarios that hold an administrator on setup once signed in (`setup_pending`). */
export function holdsWizard(scenario: MockAuthScenario): boolean {
  return (
    scenario === 'wizard' ||
    scenario === 'setup-local' ||
    scenario === 'setup-remote' ||
    scenario === 'wizard-local'
  );
}

export function mockAuthScenario(): MockAuthScenario {
  try {
    const value = globalThis.localStorage.getItem(MOCK_AUTH_KEY);
    if (value !== null && SCENARIOS.includes(value)) return value as MockAuthScenario;
  } catch {
    // No storage: the default.
  }
  return 'all';
}

/** The scenarios whose instance is in local mode: the owner has no credential (OV1b plan D6). */
function localModeScenario(scenario: MockAuthScenario): boolean {
  return LOCAL_SCENARIOS.includes(scenario);
}

/**
 * Whether the mock instance is in local mode (OV1b plan D6): the `local-owner` and `wizard-local`
 * scenarios until the owner's account is created. `InstanceView.local_mode`, the `sign_in` step and
 * every `account_required` guard read it.
 */
export function mockLocalMode(): boolean {
  return localModeScenario(mockAuthScenario()) && !mockState.setup.accountCreated;
}

const GOOGLE = {
  slug: 'google',
  display_name: 'Google',
  preset: 'google',
  start_path: '/auth/google',
} as const;
const ACME_SSO = {
  slug: 'acme-sso',
  display_name: 'Acme SSO',
  start_path: '/auth/oidc/acme-sso',
} as const;

function optionsFor(scenario: MockAuthScenario): AuthOptions {
  const base = {
    instance_name: mockInstanceName(),
    setup: 'complete',
    admin_exists: true,
    mail: true,
    magic_link: false,
  } as const;
  switch (scenario) {
    case 'google':
      return {
        ...base,
        password: false,
        providers: [GOOGLE],
        signup: 'invite',
        signup_email: false,
      };
    case 'link':
      return {
        ...base,
        magic_link: true,
        password: false,
        providers: [],
        signup: 'invite',
        signup_email: false,
      };
    case 'none':
      return { ...base, password: false, providers: [], signup: 'invite', signup_email: false };
    case 'setup-first':
      return {
        ...base,
        setup: 'pending',
        admin_exists: false,
        password: true,
        providers: [],
        signup: 'invite',
        signup_email: false,
      };
    case 'wizard':
      return {
        ...base,
        setup: 'pending',
        password: true,
        providers: [GOOGLE],
        signup: 'invite',
        signup_email: false,
      };
    case 'setup-local':
    case 'setup-remote':
      return {
        ...base,
        setup: 'pending',
        admin_exists: false,
        password: true,
        providers: [],
        signup: 'invite',
        signup_email: false,
        local: scenario === 'setup-local',
        local_sign_in: false,
      };
    case 'local-owner':
    case 'wizard-local':
      return {
        ...base,
        setup: scenario === 'wizard-local' ? 'pending' : 'complete',
        mail: false,
        password: false,
        providers: [],
        signup: 'closed',
        signup_email: false,
        local: true,
        local_sign_in: true,
      };
    case 'all':
    case 'all-link':
      return {
        ...base,
        passkey: passkeyAdvertised(),
        magic_link: scenario === 'all-link',
        password: true,
        providers: [GOOGLE, ACME_SSO],
        signup: 'domain',
        signup_email: true,
      };
  }
}

/** The invite token whose preview offers the password next to Google (visual spec, stories). */
export const MOCK_PASSWORD_INVITE = 'hrn_inv_password_example';

const passwordInvite = (): InvitePreviewWithMethods => ({
  state: 'pending',
  email: 'lena.brandt@wrapt.example',
  role: 'member',
  invited_by_name: 'Maya Lind',
  expires_at: new Date(Date.now() + 12 * 3_600_000).toISOString(),
  methods: [
    { kind: 'password', slug: 'password', display_name: 'Password' },
    { kind: 'oidc', slug: 'google', display_name: 'Google' },
  ],
});

const noStore = { 'Cache-Control': 'no-store' };
const refused = (status: number, error: string, headers: Record<string, string> = {}) =>
  HttpResponse.json({ error }, { status, headers: { ...noStore, ...headers } });
const redirectTo = (path: unknown) =>
  HttpResponse.json(
    { redirect: typeof path === 'string' && /^\/(?!\/)/.test(path) ? path : '/' },
    { headers: noStore },
  );

async function bodyOf(request: Request): Promise<Record<string, unknown>> {
  const body: unknown = await request.json().catch(() => null);
  return object(body) ? body : {};
}

/** Passwords shorter than the policy's twelve characters are refused, as the server does. */
const tooShort = (password: unknown) =>
  typeof password !== 'string' || password.length < 12
    ? HttpResponse.json(
        { error: 'invalid_password', code: 'password_too_short' },
        { status: 400, headers: noStore },
      )
    : undefined;

export const authSessionHandlers: HttpHandler[] = [
  http.get('/auth/options', () => {
    applyPasskeyScenario();
    return HttpResponse.json(optionsFor(mockAuthScenario()), { headers: noStore });
  }),

  // Before the onboarding handlers: only the password invite is answered here, any other token
  // falls through to them.
  http.post('/auth/invite/preview', async ({ request }) => {
    const body = await bodyOf(request.clone());
    return body['token'] === MOCK_PASSWORD_INVITE
      ? HttpResponse.json(passwordInvite(), { headers: noStore })
      : undefined;
  }),

  http.post('/auth/password/sign-in', async ({ request }) => {
    const body = await bodyOf(request);
    const email = typeof body['email'] === 'string' ? body['email'].trim().toLowerCase() : '';
    const user = MOCK_USERS.find((u) => u.user.email === email);
    if (!user || body['password'] === 'wrong-password-example')
      return refused(401, 'invalid_credentials');
    startMockSession(user.user.id);
    return redirectTo(body['return']);
  }),

  http.post('/auth/password/reset-request', () => new HttpResponse(null, { status: 204 })),

  http.post('/auth/password/reset', async ({ request }) => {
    const body = await bodyOf(request);
    if (body['token'] === 'expired-token-example') return refused(400, 'invalid_or_expired');
    const short = tooShort(body['password']);
    return short ?? redirectTo('/login');
  }),

  http.post('/auth/magic-link/request', () => HttpResponse.json({ status: 'accepted' })),

  http.post('/auth/magic-link/confirm', async ({ request }) => {
    const body = await bodyOf(request);
    if (body['token'] === 'expired-token-example') return refused(400, 'invalid_or_expired');
    if (body['token'] === 'wrong-browser-token-example') return refused(403, 'wrong_browser');
    const maya = MOCK_USERS[0];
    if (maya) startMockSession(maya.user.id);
    return redirectTo('/');
  }),

  http.post('/auth/signup/request', () => new HttpResponse(null, { status: 204 })),

  http.post('/auth/signup/confirm', async ({ request }) => {
    const body = await bodyOf(request);
    if (body['token'] === 'expired-token-example') return refused(400, 'invalid_or_expired');
    if (typeof body['password'] !== 'string') return HttpResponse.json({ status: 'pending' });
    return tooShort(body['password']) ?? redirectTo('/welcome');
  }),

  http.post('/auth/setup/exchange', async ({ request }) => {
    const body = await bodyOf(request);
    if (body['token'] === 'expired-token-example') return refused(400, 'invalid_or_expired');
    mockState.setup.setupSessionLive = true;
    return new HttpResponse(null, { status: 204 });
  }),

  http.get('/auth/setup/session', () => {
    // The OV1b setup scenarios start without a setup session (the code is asked first); the
    // others have always had one.
    const scenario = mockAuthScenario();
    const needsCode = scenario === 'setup-local' || scenario === 'setup-remote';
    return !needsCode || mockState.setup.setupSessionLive
      ? new HttpResponse(null, { status: 204 })
      : refused(400, 'invalid_or_expired');
  }),

  // "Just me, on this computer" (plan D6): only a proven-local request creates the owner.
  http.post('/auth/setup/owner', () => {
    if (mockState.setup.setupState !== 'pending') return new HttpResponse(null, { status: 404 });
    if (mockAuthScenario() !== 'setup-local') return refused(403, 'not_local');
    const owner = MOCK_USERS[0];
    if (owner) startMockSession(owner.user.id);
    mockState.setup.preset = 'local';
    mockState.setup.presetApplied = false;
    return redirectTo('/setup');
  }),

  // Local mode on this computer (plan D7): a later visit signs the owner in without a form.
  http.post('/auth/local/sign-in', async ({ request }) => {
    if (!localModeScenario(mockAuthScenario())) return new HttpResponse(null, { status: 404 });
    const body = await bodyOf(request);
    const owner = MOCK_USERS[0];
    if (owner) startMockSession(owner.user.id);
    return redirectTo(body['return']);
  }),

  http.post('/auth/setup/admin', async ({ request }) => {
    const body = await bodyOf(request);
    // From another computer the setup code comes first, as on the server (plan D2).
    if (mockAuthScenario() === 'setup-remote' && !mockState.setup.setupSessionLive) {
      return refused(400, 'invalid_or_expired');
    }
    // The chosen preset is recorded, not applied: setup applies it once (ADR-0123).
    const preset = MOCK_PRESETS.find((p) => p.id === body['preset']);
    if (preset) {
      mockState.setup.preset = preset.id;
      mockState.setup.presetApplied = false;
    }
    if (body['provider'] === true) return redirectTo('/auth/google?return=%2Fsetup');
    const short = tooShort(body['password']);
    if (short) return short;
    const maya = MOCK_USERS[0];
    if (maya) startMockSession(maya.user.id);
    mockState.setup.setupState = 'pending';
    return redirectTo('/setup');
  }),

  http.post('/auth/invite/password', async ({ request }) => {
    const body = await bodyOf(request);
    return tooShort(body['password']) ?? redirectTo('/welcome');
  }),
];
