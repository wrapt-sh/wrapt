import { ApiError, type FetchResultLike } from '@wrapt/api-client/query';
import type { HttpMethod, PlatformApi, PlatformPath } from '@/data/api';
import { reportMoveRefusal } from '@/shell/move/refusal';

/**
 * The unauthenticated calls of the sign-in, sign-up, reset and setup pages (ADR-0120, plan T2).
 * The identity module answers these routes with `{ "error": code }` (and `code` for a password
 * policy violation), not problem documents, so each call maps that body, the status and
 * `Retry-After` to one typed `AuthError`. Same-origin through the app's transport: the session
 * cookie travels, the `Origin` header is the page's own.
 */

export type SignupMode = 'invite' | 'domain' | 'approval' | 'closed';

/** One enabled external provider, in display order. */
export interface AuthProvider {
  slug: string;
  display_name: string;
  preset?: string;
  /** The path that starts the sign-in (it takes `?return=`). */
  start_path: string;
}

/** `GET /auth/options`. */
export interface AuthOptions {
  instance_name: string;
  setup: 'pending' | 'complete';
  admin_exists: boolean;
  password: boolean;
  providers: AuthProvider[];
  signup: SignupMode;
  /** The emailed sign-up path exists (mail and password sign-in are both on). */
  signup_email: boolean;
  mail: boolean;
  /** Passkey sign-in is on and usable here (OS6h). Absent from an older server: read as off. */
  passkey?: boolean;
  /** The emailed sign-in link is on (the method is enabled and the instance can send mail). */
  magic_link: boolean;
  /**
   * This request is proven to come from the computer Wrapt runs on (plan D1): setup needs no
   * code, and "Just me, on this computer" is open. Absent from an older server: read as off.
   */
  local?: boolean;
  /** Local mode is on and `local` holds: `POST /auth/local/sign-in` signs this browser in. */
  local_sign_in?: boolean;
}

export type AuthErrorKind =
  | 'invalid_credentials'
  | 'throttled'
  | 'invalid_password'
  | 'signup_closed'
  | 'invalid_or_expired'
  | 'wrong_browser'
  | 'invite_invalid'
  | 'invite_used'
  | 'invite_revoked'
  | 'invite_expired'
  | 'password_off'
  | 'no_trusted_provider'
  | 'invalid_email'
  | 'not_found'
  | 'unavailable'
  | 'onboarding_required'
  | 'not_local'
  | 'admin_exists'
  | 'network'
  | 'other';

const KNOWN: ReadonlySet<string> = new Set<AuthErrorKind>([
  'invalid_credentials',
  'invalid_password',
  'signup_closed',
  'invalid_or_expired',
  'wrong_browser',
  'invite_invalid',
  'invite_used',
  'invite_revoked',
  'invite_expired',
  'password_off',
  'no_trusted_provider',
  'unavailable',
  'not_local',
  'admin_exists',
]);

/** A refused or failed call. `passwordCode` is the policy code of `invalid_password`. */
export class AuthError extends Error {
  readonly kind: AuthErrorKind;
  readonly status: number;
  /** The server's own `error` string, whatever it was. */
  readonly serverCode: string | undefined;
  /** `password_too_short`, `password_too_common`, ... on `invalid_password`. */
  readonly passwordCode: string | undefined;
  /** Seconds from `Retry-After` on a throttled answer. */
  readonly retryAfterSeconds: number | undefined;

  constructor(init: {
    kind: AuthErrorKind;
    status: number;
    serverCode?: string | undefined;
    passwordCode?: string | undefined;
    retryAfterSeconds?: number | undefined;
  }) {
    super(init.serverCode ?? init.kind);
    this.name = 'AuthError';
    this.kind = init.kind;
    this.status = init.status;
    this.serverCode = init.serverCode;
    this.passwordCode = init.passwordCode;
    this.retryAfterSeconds = init.retryAfterSeconds;
  }
}

/** The wait the server named, in seconds; a minute when it named none. */
const DEFAULT_RETRY_SECONDS = 60;

function retryAfterSeconds(response: Response): number {
  const value = Number(response.headers.get('Retry-After'));
  return Number.isFinite(value) && value > 0 ? Math.ceil(value) : DEFAULT_RETRY_SECONDS;
}

function textOf(body: unknown, key: string): string | undefined {
  if (typeof body !== 'object' || body === null) return undefined;
  const value = (body as Record<string, unknown>)[key];
  return typeof value === 'string' ? value : undefined;
}

/** Maps a failed exchange to an `AuthError`. */
export function toAuthError(error: unknown, response: Response): AuthError {
  const serverCode = textOf(error, 'error');
  const status = response.status;
  if (serverCode === 'try_again_later' || status === 429) {
    return new AuthError({
      kind: 'throttled',
      status,
      serverCode,
      retryAfterSeconds: retryAfterSeconds(response),
    });
  }
  if (serverCode === 'invalid_email' || serverCode === 'email_unavailable') {
    return new AuthError({ kind: 'invalid_email', status, serverCode });
  }
  // The onboarding gate answers with a problem body (`code`), the identity pages with `error`.
  if (
    status === 403 &&
    (serverCode === 'onboarding_required' || textOf(error, 'code') === 'onboarding_required')
  ) {
    return new AuthError({ kind: 'onboarding_required', status, serverCode });
  }
  if (serverCode !== undefined && KNOWN.has(serverCode)) {
    return new AuthError({
      kind: serverCode as AuthErrorKind,
      status,
      serverCode,
      passwordCode: serverCode === 'invalid_password' ? textOf(error, 'code') : undefined,
    });
  }
  if (status === 404) return new AuthError({ kind: 'not_found', status, serverCode });
  if (status === 503) return new AuthError({ kind: 'unavailable', status, serverCode });
  return new AuthError({ kind: 'other', status, serverCode });
}

async function send<T>(
  api: PlatformApi,
  method: HttpMethod,
  path: string,
  body?: unknown,
  signal?: AbortSignal,
): Promise<T | undefined> {
  let result: FetchResultLike<T>;
  try {
    result = await api.request<T>(method, path as PlatformPath, {
      ...(body === undefined ? {} : { body }),
      signal,
    });
  } catch (error) {
    // A cancellation stays one; any other transport failure is a `network` error.
    if (error instanceof ApiError) {
      throw new AuthError({ kind: 'network', status: error.status });
    }
    throw error;
  }
  if (result.error !== undefined || !result.response.ok) {
    reportMoveRefusal(result.response.status, result.error);
    throw toAuthError(result.error, result.response);
  }
  return result.data;
}

/** `GET /auth/options`. */
export async function getOptions(api: PlatformApi, signal?: AbortSignal): Promise<AuthOptions> {
  const data = await send<AuthOptions>(api, 'GET', '/auth/options', undefined, signal);
  if (data === undefined) throw new AuthError({ kind: 'other', status: 200 });
  return data;
}

interface Redirect {
  redirect: string;
}

async function redirectOf(promise: Promise<Redirect | undefined>): Promise<string> {
  const data = await promise;
  return data?.redirect ?? '/';
}

/** `POST /auth/password/sign-in`: the path to go to. */
export function signIn(
  api: PlatformApi,
  body: { email: string; password: string; return?: string },
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/password/sign-in', body, signal));
}

/** `POST /auth/password/reset-request`: the same answer for every address. */
export async function requestReset(
  api: PlatformApi,
  email: string,
  signal?: AbortSignal,
): Promise<void> {
  await send(api, 'POST', '/auth/password/reset-request', { email }, signal);
}

/** `POST /auth/password/reset`: sets the password; the path to go to. */
export function completeReset(
  api: PlatformApi,
  body: { token: string; password: string },
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/password/reset', body, signal));
}

/** `POST /auth/signup/request`: the same answer for every address. */
export async function requestSignup(
  api: PlatformApi,
  email: string,
  signal?: AbortSignal,
): Promise<void> {
  await send(api, 'POST', '/auth/signup/request', { email }, signal);
}

export type SignupConfirmed = { kind: 'signed_in'; redirect: string } | { kind: 'pending' };

/** `POST /auth/signup/confirm`: signed in (domain mode) or filed for approval. */
export async function confirmSignup(
  api: PlatformApi,
  body: { token: string; password?: string; display_name?: string },
  signal?: AbortSignal,
): Promise<SignupConfirmed> {
  const data = await send<Partial<Redirect> & { status?: string }>(
    api,
    'POST',
    '/auth/signup/confirm',
    body,
    signal,
  );
  if (data?.redirect !== undefined) return { kind: 'signed_in', redirect: data.redirect };
  return { kind: 'pending' };
}

/** `POST /auth/setup/exchange`: trades the setup link's token for the setup cookie. */
export async function exchangeSetup(
  api: PlatformApi,
  token: string,
  signal?: AbortSignal,
): Promise<void> {
  await send(api, 'POST', '/auth/setup/exchange', { token }, signal);
}

/** `GET /auth/setup/session`: whether the setup cookie is a live setup session. */
export async function getSetupSession(api: PlatformApi, signal?: AbortSignal): Promise<boolean> {
  try {
    await send(api, 'GET', '/auth/setup/session', undefined, signal);
    return true;
  } catch (error) {
    if (error instanceof AuthError && error.kind !== 'network' && error.kind !== 'unavailable') {
      return false;
    }
    throw error;
  }
}

export interface FirstAdmin {
  email: string;
  display_name: string;
  /** `local` ("Just me, on this computer"), `personal` ("Just me, on a server") or `company`. */
  preset: 'local' | 'personal' | 'company';
  /** Exactly one of the two: a password, or `provider: true`. */
  password?: string;
  provider?: boolean;
}

/**
 * `POST /auth/setup/admin`: creates the first administrator. The answer is where to go:
 * `/setup` after a password, or the provider's start path (with `return=/setup`) after the
 * provider choice.
 */
export function createAdmin(
  api: PlatformApi,
  body: FirstAdmin,
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/setup/admin', body, signal));
}

/**
 * `POST /auth/setup/owner`: "Just me, on this computer" (plan D6). The server creates the one
 * person, an administrator with no credential, and signs this browser in. `403 not_local` when
 * the request is not proven local, `409 admin_exists` when an administrator exists. The answer
 * is where to go (`/setup`, now signed in).
 */
export function createLocalOwner(api: PlatformApi, signal?: AbortSignal): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/setup/owner', {}, signal));
}

/**
 * `POST /auth/local/sign-in`: signs the local owner in from this computer (plan D7). Any
 * refusal is a plain `404` (`not_found`); the answer is the path to go to.
 */
export function signInLocal(
  api: PlatformApi,
  body: { return?: string },
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/local/sign-in', body, signal));
}

/** `POST /auth/invite/password`: joins with a password; the path to go to. */
export function invitePassword(
  api: PlatformApi,
  body: { token: string; password: string; display_name?: string },
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/invite/password', body, signal));
}

/**
 * `POST /auth/magic-link/request`: the same answer for every address. `return` is an optional
 * same-origin path to land on after sign-in. A 404 (`not_found`) means the instance has the
 * method off.
 */
export async function requestMagicLink(
  api: PlatformApi,
  body: { email: string; return?: string },
  signal?: AbortSignal,
): Promise<void> {
  await send(api, 'POST', '/auth/magic-link/request', body, signal);
}

/**
 * `POST /auth/magic-link/confirm`: consumes the link's token (the cookie of the browser that
 * asked travels with it); the path to go to. `wrong_browser` leaves the link unused.
 */
export function confirmMagicLink(
  api: PlatformApi,
  token: string,
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/magic-link/confirm', { token }, signal));
}
