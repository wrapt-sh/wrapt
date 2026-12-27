import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, authenticateUnsafe, object, problem } from './http';
import { MOCK_USERS } from './fixtures';
import { mockState, startMockSession } from './state';

/**
 * The passkey endpoints (OS6h, ADR-0120 section 3): the caller's list, rename and remove, the
 * registration, sign-in and step-up ceremonies. The mock accepts any credential the browser (or a
 * test's fake `navigator.credentials`) produces. State is `mockState.passkeys`: tests and visual
 * specs turn the method off, make removal the last method, or require a fresh sign-in
 * (`mockState.stepUpRequired`).
 */

/**
 * `localStorage['wrapt.mock.passkeys']` picks the starting state (the visual specs set it):
 * `empty` (none yet), `one` (a single passkey that is the only way in), `off` (method off, the
 * passkeys kept) or `stepup` (the next add or remove asks for a fresh sign-in). Read once.
 */
export const MOCK_PASSKEYS_KEY = 'wrapt.mock.passkeys';
let scenarioRead = false;

function scenarioValue(): string | null {
  try {
    return globalThis.localStorage.getItem(MOCK_PASSKEYS_KEY);
  } catch {
    return null; // No storage: the default.
  }
}

/**
 * Whether `GET /auth/options` advertises passkey sign-in: only when the scenario key is set, so
 * the other screens' baselines keep their sign-in card. Set it to any scenario name to see the
 * button in `pnpm dev:mock`.
 */
export function passkeyAdvertised(): boolean {
  return scenarioValue() !== null && mockState.passkeys.enabled;
}

export function applyPasskeyScenario(): void {
  if (scenarioRead) return;
  scenarioRead = true;
  const value = scenarioValue();
  const state = mockState.passkeys;
  if (value === 'empty') state.items = [];
  if (value === 'one') {
    state.items = state.items.slice(0, 1);
    state.onlyMethod = true;
  }
  if (value === 'off') state.enabled = false;
  if (value === 'stepup') mockState.stepUpRequired = true;
}

const noStore = { 'Cache-Control': 'no-store' };
const MAX_PASSKEYS = 10;

const refused = (status: number, error: string, headers: Record<string, string> = {}) =>
  HttpResponse.json({ error }, { status, headers: { ...noStore, ...headers } });

const redirectTo = (path: unknown) =>
  HttpResponse.json(
    { redirect: typeof path === 'string' && /^\/(?!\/|\\)/.test(path) ? path : '/' },
    { headers: noStore },
  );

async function bodyOf(request: Request): Promise<Record<string, unknown>> {
  const body: unknown = await request.json().catch(() => null);
  return object(body) ? body : {};
}

const stepUp = () =>
  problem(403, 'step_up_required', 'Confirm it is you', {
    detail: 'Sign in again to change your passkeys.',
  });

/** The base64url challenge every mock ceremony uses (not secret: it is fictional). */
const CHALLENGE = 'bW9jay1jaGFsbGVuZ2UtZXhhbXBsZQ';
let counter = 0;

export const passkeyHandlers: HttpHandler[] = [
  http.get('/api/v1/me/passkeys', () => {
    applyPasskeyScenario();
    const auth = authenticate();
    if (auth instanceof Response) return auth;
    const { enabled, supported, items } = mockState.passkeys;
    return HttpResponse.json({ enabled, supported, items }, { headers: noStore });
  }),

  http.patch('/api/v1/me/passkeys/:id', async ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const item = mockState.passkeys.items.find((p) => p.id === params['id']);
    if (!item) return problem(404, 'not_found');
    const body = await bodyOf(request);
    const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
    if (name.length < 1 || name.length > 60) {
      return problem(422, 'validation_failed', 'Invalid name', {
        errors: [{ pointer: '/name', code: 'length', message: 'Use 1 to 60 characters' }],
      });
    }
    item.name = name;
    return HttpResponse.json(item, { headers: noStore });
  }),

  http.delete('/api/v1/me/passkeys/:id', ({ request, params }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (mockState.stepUpRequired) return stepUp();
    const { items, onlyMethod } = mockState.passkeys;
    const index = items.findIndex((p) => p.id === params['id']);
    if (index < 0) return problem(404, 'not_found');
    if (items.length === 1 && onlyMethod) {
      return problem(409, 'conflict', 'This is your only way to sign in', {
        reason: 'last_sign_in_method',
      });
    }
    items.splice(index, 1);
    return new HttpResponse(null, { status: 204 });
  }),

  http.post('/auth/passkey/register/start', ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (!mockState.passkeys.enabled) return new HttpResponse(null, { status: 404 });
    if (mockState.stepUpRequired) return refused(403, 'step_up_required');
    return HttpResponse.json(
      {
        challenge_id: 'mock-register-challenge',
        options: {
          publicKey: {
            rp: { id: 'localhost', name: 'Wrapt' },
            user: {
              id: 'bW9jay11c2Vy',
              name: auth.user.user.email,
              displayName: auth.user.user.display_name,
            },
            challenge: CHALLENGE,
            pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
            excludeCredentials: [],
            authenticatorSelection: { residentKey: 'required', userVerification: 'preferred' },
          },
        },
      },
      { headers: noStore },
    );
  }),

  http.post('/auth/passkey/register/finish', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (!mockState.passkeys.enabled) return new HttpResponse(null, { status: 404 });
    if (mockState.stepUpRequired) return refused(403, 'step_up_required');
    const body = await bodyOf(request);
    if (!object(body['credential'])) return refused(400, 'passkey_failed');
    if (mockState.passkeys.items.length >= MAX_PASSKEYS) return refused(409, 'passkey_limit');
    counter += 1;
    const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
    const item = {
      id: `0192f3a0-0000-7000-8000-${String(counter).padStart(12, '0')}`,
      name: name || `Passkey ${String(mockState.passkeys.items.length + 1)}`,
      created_at: new Date().toISOString(),
      last_used_at: null,
    };
    mockState.passkeys.items.push(item);
    return HttpResponse.json(item, { headers: noStore });
  }),

  http.post('/auth/passkey/authenticate/start', () => {
    if (!mockState.passkeys.enabled) return new HttpResponse(null, { status: 404 });
    return HttpResponse.json(
      {
        challenge_id: 'mock-signin-challenge',
        options: {
          publicKey: { challenge: CHALLENGE, rpId: 'localhost', userVerification: 'preferred' },
        },
      },
      { headers: noStore },
    );
  }),

  http.post('/auth/passkey/authenticate/finish', async ({ request }) => {
    if (!mockState.passkeys.enabled) return new HttpResponse(null, { status: 404 });
    const body = await bodyOf(request);
    const user = MOCK_USERS[0];
    if (!object(body['credential']) || !user) return refused(400, 'passkey_failed');
    startMockSession(user.user.id);
    return redirectTo(body['return']);
  }),

  http.post('/auth/passkey/step-up/start', ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    if (!mockState.passkeys.enabled) return new HttpResponse(null, { status: 404 });
    if (mockState.passkeys.items.length === 0) return refused(409, 'no_passkey');
    return HttpResponse.json(
      {
        challenge_id: 'mock-stepup-challenge',
        options: {
          publicKey: { challenge: CHALLENGE, rpId: 'localhost', userVerification: 'preferred' },
        },
      },
      { headers: noStore },
    );
  }),

  http.post('/auth/passkey/step-up/finish', async ({ request }) => {
    const auth = authenticateUnsafe(request);
    if (auth instanceof Response) return auth;
    const body = await bodyOf(request);
    if (!object(body['credential'])) return refused(400, 'passkey_failed');
    mockState.stepUpRequired = false;
    mockState.authTime = Date.now();
    return redirectTo(body['return']);
  }),
];
