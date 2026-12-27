import { ApiError, type FetchResultLike } from '@wrapt/api-client/query';
import type { HttpMethod, PlatformApi, PlatformPath } from '@/data/api';
import type {
  AssertionJson,
  CreationOptionsJson,
  RegistrationJson,
  RequestOptionsJson,
} from './webauthn';

/**
 * The passkey calls (OS6h, ADR-0120 section 3, plan P3, P7, P8, P16): `/api/v1/me/passkeys` and the
 * `/auth/passkey/*` ceremony routes. Hand-written over `api.request` until the generated client
 * carries the `/me/passkeys` operations. The ceremony routes answer `{ "error": code }`, the
 * management routes problem documents; both map to one typed `PasskeyError`. The CSRF header and
 * the session cookie come from the app's transport.
 */

/** One registered passkey. The id is for the calls only; the screen shows the name and dates. */
export interface PasskeyItem {
  id: string;
  name: string;
  created_at: string;
  last_used_at: string | null;
}

/** `GET /api/v1/me/passkeys`. */
export interface PasskeyList {
  /** The method is turned on for the workspace. */
  enabled: boolean;
  /** The server can run a ceremony (its public address is a valid relying-party origin). */
  supported: boolean;
  items: PasskeyItem[];
}

export type PasskeyErrorKind =
  | 'step_up_required'
  | 'no_passkey'
  | 'origin_mismatch'
  | 'invalid_name'
  | 'passkey_limit'
  | 'last_sign_in_method'
  | 'passkey_failed'
  | 'throttled'
  | 'not_found'
  | 'network'
  | 'other';

const KNOWN: ReadonlySet<string> = new Set<PasskeyErrorKind>([
  'step_up_required',
  'no_passkey',
  'origin_mismatch',
  'invalid_name',
  'passkey_limit',
  'last_sign_in_method',
  'passkey_failed',
]);

/** A refused or failed passkey call. */
export class PasskeyError extends Error {
  readonly kind: PasskeyErrorKind;
  readonly status: number;
  /** Seconds from `Retry-After` on a throttled answer. */
  readonly retryAfterSeconds: number | undefined;

  constructor(kind: PasskeyErrorKind, status: number, retryAfterSeconds?: number) {
    super(kind);
    this.name = 'PasskeyError';
    this.kind = kind;
    this.status = status;
    this.retryAfterSeconds = retryAfterSeconds;
  }
}

function field(body: unknown, key: string): unknown {
  return typeof body === 'object' && body !== null
    ? (body as Record<string, unknown>)[key]
    : undefined;
}

function retryAfter(response: Response): number {
  const value = Number(response.headers.get('Retry-After'));
  return Number.isFinite(value) && value > 0 ? Math.ceil(value) : 60;
}

/** Maps a failed exchange to a `PasskeyError`. */
export function toPasskeyError(error: unknown, response: Response): PasskeyError {
  const status = response.status;
  const code = [field(error, 'error'), field(error, 'code')].find(
    (v): v is string => typeof v === 'string',
  );
  if (status === 429 || code === 'try_again_later') {
    return new PasskeyError('throttled', status, retryAfter(response));
  }
  if (field(error, 'reason') === 'last_sign_in_method') {
    return new PasskeyError('last_sign_in_method', status);
  }
  if (code !== undefined && KNOWN.has(code))
    return new PasskeyError(code as PasskeyErrorKind, status);
  const errors = field(error, 'errors');
  if (
    status === 422 &&
    Array.isArray(errors) &&
    errors.some((e: unknown) => field(e, 'pointer') === '/name')
  ) {
    return new PasskeyError('invalid_name', status);
  }
  if (status === 404) return new PasskeyError('not_found', status);
  return new PasskeyError('other', status);
}

const asPath = (path: string) => path as PlatformPath;

async function send<T>(
  api: PlatformApi,
  method: HttpMethod,
  path: string,
  body?: unknown,
  signal?: AbortSignal,
  pathParams?: Record<string, string>,
): Promise<T | undefined> {
  let result: FetchResultLike<T>;
  try {
    result = await api.request<T>(method, asPath(path), {
      ...(body === undefined ? {} : { body }),
      ...(pathParams === undefined ? {} : { pathParams }),
      signal,
    });
  } catch (error) {
    if (error instanceof ApiError) throw new PasskeyError('network', error.status);
    throw error;
  }
  if (result.error !== undefined || !result.response.ok) {
    throw toPasskeyError(result.error, result.response);
  }
  return result.data;
}

/** The list as the aux query fetches it: the raw result (the data layer unwraps it). */
export function listPasskeysResult(
  api: PlatformApi,
  signal?: AbortSignal,
): Promise<FetchResultLike<PasskeyList>> {
  return api.request<PasskeyList>('GET', asPath('/api/v1/me/passkeys'), { signal });
}

interface Started<O> {
  challenge_id: string;
  options: O;
}

async function started<O>(promise: Promise<Started<O> | undefined>): Promise<Started<O>> {
  const data = await promise;
  if (data === undefined) throw new PasskeyError('other', 200);
  return data;
}

/** `POST /auth/passkey/register/start`. Needs a fresh sign-in (`step_up_required`). */
export function startRegistration(api: PlatformApi, signal?: AbortSignal) {
  return started(
    send<Started<CreationOptionsJson>>(api, 'POST', '/auth/passkey/register/start', {}, signal),
  );
}

/** `POST /auth/passkey/register/finish`. */
export async function finishRegistration(
  api: PlatformApi,
  body: { challenge_id: string; name?: string; credential: RegistrationJson },
  signal?: AbortSignal,
): Promise<PasskeyItem> {
  const data = await send<PasskeyItem>(api, 'POST', '/auth/passkey/register/finish', body, signal);
  if (data === undefined) throw new PasskeyError('other', 200);
  return data;
}

/** `POST /auth/passkey/authenticate/start`: the usernameless sign-in. */
export function startAuthentication(api: PlatformApi, signal?: AbortSignal) {
  return started(
    send<Started<RequestOptionsJson>>(api, 'POST', '/auth/passkey/authenticate/start', {}, signal),
  );
}

/** `POST /auth/passkey/step-up/start`: confirm with a passkey of the signed-in person. */
export function startStepUp(api: PlatformApi, signal?: AbortSignal) {
  return started(
    send<Started<RequestOptionsJson>>(api, 'POST', '/auth/passkey/step-up/start', {}, signal),
  );
}

interface Redirect {
  redirect: string;
}

async function redirectOf(promise: Promise<Redirect | undefined>): Promise<string> {
  return (await promise)?.redirect ?? '/';
}

type Finish = { challenge_id: string; credential: AssertionJson; return?: string };

/** `POST /auth/passkey/authenticate/finish`: signs in; the path to go to. */
export function finishAuthentication(
  api: PlatformApi,
  body: Finish,
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/passkey/authenticate/finish', body, signal));
}

/** `POST /auth/passkey/step-up/finish`: a fresh sign-in; the path to go to. */
export function finishStepUp(
  api: PlatformApi,
  body: Finish,
  signal?: AbortSignal,
): Promise<string> {
  return redirectOf(send<Redirect>(api, 'POST', '/auth/passkey/step-up/finish', body, signal));
}

/** `PATCH /api/v1/me/passkeys/{id}`. */
export async function renamePasskey(
  api: PlatformApi,
  id: string,
  name: string,
  signal?: AbortSignal,
): Promise<void> {
  await send(api, 'PATCH', '/api/v1/me/passkeys/{id}', { name }, signal, { id });
}

/** `DELETE /api/v1/me/passkeys/{id}`. Refused for the last sign-in method and without a fresh sign-in. */
export async function removePasskey(
  api: PlatformApi,
  id: string,
  signal?: AbortSignal,
): Promise<void> {
  await send(api, 'DELETE', '/api/v1/me/passkeys/{id}', undefined, signal, { id });
}
