import { ApiError, unwrap } from '@wrapt/api-client/query';
import { sessionStore } from '@/data/session';
import type { PlatformApi } from '@/data/api';
import { passwordProblemMessage } from '@/shell/onboarding/public/strength';

/** The body of `POST /me/account:create` (OV1b plan D8); `display_name` is left out when empty. */
export interface AccountCreate {
  email: string;
  display_name?: string;
  password: string;
}

/**
 * Turns the local owner's no-account Wrapt into one with an account: a real address, a name and a
 * password. Only the local owner can call it (anyone else gets `404`). Success is `204` with a new
 * session cookie, so the CSRF token changes: call `reloadSession` afterwards. Failures:
 * `403 step_up_required`, `422 validation_failed` with `errors[]` (see `accountFieldErrors`) and
 * `409 conflict` with an `/email` field error `email_unavailable`. The server never stores this request under an `Idempotency-Key`: it
 * carries a password.
 */
export async function createAccount(api: PlatformApi, body: AccountCreate): Promise<void> {
  unwrap(await api.request<undefined>('POST', '/api/v1/me/account:create', { body }));
}

/**
 * Reads bootstrap again and keeps its CSRF token: the account creation started a new session, and
 * every later write needs the new token. A failure is ignored here: the next request reports it.
 */
export async function reloadSession(api: PlatformApi): Promise<void> {
  try {
    const bootstrap = await api.getBootstrap();
    sessionStore.getState().setSession({
      csrfToken: bootstrap.csrf_token,
      userId: bootstrap.user.id,
      role: bootstrap.role,
    });
  } catch {
    // The next request reports a lost session.
  }
}

/** The server's answer to the form, as a message under each field. */
export interface AccountFieldErrors {
  name?: string;
  email?: string;
  password?: string;
}

/** Reads `422 validation_failed` `errors[]` (`/email`, `/password`, `/display_name`). */
export function accountFieldErrors(error: unknown): AccountFieldErrors {
  if (!(error instanceof ApiError) || error.kind !== 'validation') return {};
  const out: AccountFieldErrors = {};
  for (const item of error.problem?.errors ?? []) {
    if (item.pointer === '/email') out.email = 'Enter a valid email address.';
    else if (item.pointer === '/password') out.password = passwordProblemMessage(item.code);
    else if (item.pointer === '/display_name') out.name = 'Use a shorter name.';
  }
  return out;
}

/**
 * `409 conflict` with an `/email` field error `email_unavailable` (the server's shape): another
 * person has this address. A top-level `code: email_unavailable` is accepted too.
 */
export function isEmailUnavailable(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    error.kind === 'conflict' &&
    (error.code === 'email_unavailable' ||
      (error.problem?.errors ?? []).some((item) => item.code === 'email_unavailable'))
  );
}

/** `409 account_required`: the action needs the owner's account first (OV1b plan D8). */
export function isAccountRequired(error: unknown): boolean {
  return (
    error instanceof ApiError && error.kind === 'conflict' && error.code === 'account_required'
  );
}
