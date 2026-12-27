import { ApiError, unwrap } from '@wrapt/api-client/query';
import type { Me } from '@wrapt/api-client/platform';
import type { PlatformApi } from '@/data/api';

/** The body of `PATCH /api/v1/me`: only the members that change. */
export interface MeUpdate {
  display_name?: string;
  timezone?: string;
}

/**
 * Saves the local owner's own name and time zone. Failures: `403 forbidden` (not a browser
 * session), `409 conflict` with the reason `profile_managed` (not the local owner, or local mode
 * ended) and `422 validation_failed` with `errors[]` (see `profileFieldErrors`).
 */
export async function updateMe(api: PlatformApi, body: MeUpdate): Promise<Me> {
  return unwrap(await api.request<Me>('PATCH', '/api/v1/me', { body }));
}

/** The server's answer to the form, as a message under each field. */
export interface ProfileFieldErrors {
  name?: string;
  timezone?: string;
}

export const NAME_MESSAGE = 'Enter a name of up to 100 characters.';
export const TIMEZONE_MESSAGE = 'Choose a time zone from the list.';

/** Reads `422 validation_failed` `errors[]` (`/display_name`, `/timezone`). */
export function profileFieldErrors(error: unknown): ProfileFieldErrors {
  if (!(error instanceof ApiError) || error.kind !== 'validation') return {};
  const out: ProfileFieldErrors = {};
  for (const item of error.problem?.errors ?? []) {
    if (item.pointer === '/display_name') out.name = NAME_MESSAGE;
    else if (item.pointer === '/timezone') out.timezone = TIMEZONE_MESSAGE;
  }
  return out;
}

/** `409 conflict` with the reason `profile_managed`: the profile is not editable here. */
export function isProfileManaged(error: unknown): boolean {
  if (!(error instanceof ApiError) || error.kind !== 'conflict') return false;
  const reason = (error.problem as { reason?: unknown } | undefined)?.reason;
  return reason === 'profile_managed';
}
