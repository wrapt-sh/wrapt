import type { Paths } from '@wrapt/api-client/client';
import { ApiError, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** `GET /api/v1/me/password`: whether a password is set, and since when. Never the hash. */
export type PasswordStatus = Json<Paths['/api/v1/me/password']['get']['responses'][200]>;
/** `GET /api/v1/me/sign-in-methods`: the password, the linked identities, the linkable providers. */
export type SignInMethods = Json<Paths['/api/v1/me/sign-in-methods']['get']['responses'][200]>;
export type LinkedIdentity = SignInMethods['identities'][number];
export type LinkableProvider = SignInMethods['linkable'][number];
/** `POST /api/v1/me/sign-in-methods/{slug}:link`: where to send the browser. */
export type LinkStarted = Json<
  Paths['/api/v1/me/sign-in-methods/{slug}:link']['post']['responses'][200]
>;

export const fetchPasswordStatus = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<PasswordStatus>('GET', '/api/v1/me/password', { signal });

export const fetchSignInMethods = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<SignInMethods>('GET', '/api/v1/me/sign-in-methods', { signal });

/** The body of `POST /me/password:change`; `current_password` is left out for a first password. */
export interface PasswordChange {
  current_password?: string;
  new_password: string;
}

/**
 * Sets or changes the password. A change signs the other sessions out. Failures: `422
 * validation_failed` with `errors[]` (see `passwordFieldErrors`) and `403 step_up_required`. The
 * server never stores this request under an `Idempotency-Key`: it carries passwords.
 */
export async function changePassword(api: PlatformApi, body: PasswordChange): Promise<void> {
  unwrap(await api.request<undefined>('POST', '/api/v1/me/password:change', { body }));
}

/**
 * Starts linking a provider (`slug` is a provider's slug or `google`); the browser then goes to
 * `start_url` and the provider's callback finishes the link. Needs a recent sign-in.
 */
export async function startLink(api: PlatformApi, slug: string): Promise<LinkStarted> {
  return unwrap(
    await api.request<LinkStarted>('POST', '/api/v1/me/sign-in-methods/{slug}:link', {
      pathParams: { slug },
    }),
  );
}

/**
 * Unlinks an identity (`id` is `google` or the identity's uuid). `409` with the reason
 * `last_sign_in_method` when it is the person's only way in.
 */
export async function unlinkIdentity(api: PlatformApi, id: string): Promise<void> {
  unwrap(
    await api.request<undefined>('DELETE', '/api/v1/me/sign-in-methods/{id}', {
      pathParams: { id },
    }),
  );
}

/** The server's answer to a password change, by the field it is about. */
export interface PasswordFieldErrors {
  /** The policy `code` on `/new_password` (`password_too_short`, `password_too_common`, ...). */
  newPassword?: string;
  /** Set when `/current_password` is `incorrect` (or missing). */
  currentIncorrect?: boolean;
}

/** Reads `422 validation_failed` `errors[]` of `POST /me/password:change`. */
export function passwordFieldErrors(error: unknown): PasswordFieldErrors {
  if (!(error instanceof ApiError) || error.kind !== 'validation') return {};
  const out: PasswordFieldErrors = {};
  for (const item of error.problem?.errors ?? []) {
    if (item.pointer === '/new_password') out.newPassword = item.code;
    else if (item.pointer === '/current_password') out.currentIncorrect = true;
  }
  return out;
}

/** Whether an unlink was refused because it is the person's last usable way to sign in. */
export function isLastSignInMethod(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    error.kind === 'conflict' &&
    error.problem?.reason === 'last_sign_in_method'
  );
}
