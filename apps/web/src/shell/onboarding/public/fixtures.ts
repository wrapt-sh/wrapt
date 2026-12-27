import type { InviteRetry } from '@wrapt/api-client/platform';
import { createStubApi, type PlatformApi } from '@/data/api';
import type { InvitePreviewWithMethods } from './invite-api';
import type { AuthOptions, AuthProvider } from './auth-api';

/** What a fake endpoint answers: data, or an error status with an optional problem code. */
export type FakeAnswer =
  | { data: unknown }
  | {
      status: number;
      code?: string;
      extension?: Record<string, unknown>;
      /** The exact JSON body of the failure (the identity pages answer `{ error, code? }`). */
      body?: Record<string, unknown>;
      /** Response headers, for example `Retry-After`. */
      headers?: Record<string, string>;
    };

export type FakeRoutes = Partial<Record<string, FakeAnswer | (() => FakeAnswer)>>;

/**
 * An API for the public pages' tests and stories (fictional data): `request` answers by
 * `METHOD path`, and any other call fails as the stub API does. `calls` records what was sent.
 */
export function fakePublicApi(routes: FakeRoutes) {
  const calls: { key: string; body: unknown }[] = [];
  const request = (method: string, path: string, options?: { body?: unknown }) => {
    const key = `${method} ${path}`;
    calls.push({ key, body: options?.body });
    const route = routes[key];
    const answer = typeof route === 'function' ? route() : route;
    if (answer === undefined) {
      return Promise.resolve({
        error: { type: 'x', title: 'Not found', status: 404, code: 'not_found' },
        response: new Response(null, { status: 404 }),
      });
    }
    if ('data' in answer) return Promise.resolve({ data: answer.data, response: new Response() });
    return Promise.resolve({
      error: answer.body ?? {
        type: 'x',
        title: 'Error',
        status: answer.status,
        code: answer.code ?? 'error',
        ...answer.extension,
      },
      response: new Response(null, {
        status: answer.status,
        ...(answer.headers ? { headers: answer.headers } : {}),
      }),
    });
  };
  const api: PlatformApi = createStubApi({ request: request as never });
  return { api, calls };
}

export const memberPreview: InvitePreviewWithMethods = {
  state: 'pending',
  email: 'lena.brandt@wrapt.example',
  role: 'member',
  invited_by_name: 'Maya Ortiz',
  expires_at: '2026-11-03T10:00:00Z',
};

export const guestPreview: InvitePreviewWithMethods = {
  ...memberPreview,
  email: 'ines.duarte@partner.example',
  role: 'guest',
};

export const memberRetry: InviteRetry = {
  state: 'pending',
  email: 'lena.brandt@wrapt.example',
  role: 'member',
  invited_by_name: 'Maya Ortiz',
};

export const googleProvider: AuthProvider = {
  slug: 'google',
  display_name: 'Google',
  preset: 'google',
  start_path: '/auth/google',
};

/** `GET /auth/options` of a configured instance: Google and password, invite-only. */
export const baseOptions: AuthOptions = {
  instance_name: 'Acme',
  setup: 'complete',
  admin_exists: true,
  password: true,
  providers: [googleProvider],
  signup: 'invite',
  signup_email: false,
  mail: true,
  magic_link: false,
};

export const acmeSso: AuthProvider = {
  slug: 'acme-sso',
  display_name: 'Acme SSO',
  start_path: '/auth/oidc/acme-sso',
};
