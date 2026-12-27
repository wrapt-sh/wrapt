import { ApiError, type FetchResultLike } from '@wrapt/api-client/query';
import type { HttpMethod, PlatformApi, PlatformPath } from '@/data/api';
import { AuthError, toAuthError } from '@/shell/onboarding/public/auth-api';

/**
 * The way back on a new local Wrapt (OV4g, ADR-0125 section 4): `GET`, `POST /auth/setup/move-in`
 * and `POST /auth/setup/move-in:stop`. They are the setup entry's own routes, open only on the
 * computer Wrapt runs on while setup is pending, and are not in OpenAPI. Like the other setup
 * routes they answer `{ "error": code }`, which `toAuthError` keeps as `serverCode`.
 */

/** Where the dialer stands. `none` is the answer when no dialer was ever started. */
export type MoveInState =
  'none' | 'dialing' | 'connected' | 'receiving' | 'ready' | 'committed' | 'stopped';

const STATES: ReadonlySet<string> = new Set<MoveInState>([
  'none',
  'dialing',
  'connected',
  'receiving',
  'ready',
  'committed',
  'stopped',
]);

/** What `GET /auth/setup/move-in` says. */
export interface MoveInView {
  state: MoveInState;
  /** The server's address. */
  source: string | null;
  /** The last thing that went wrong, in plain words, while the dialer keeps trying. */
  error: string | null;
}

async function call(
  api: PlatformApi,
  method: HttpMethod,
  path: string,
  body?: unknown,
  signal?: AbortSignal,
): Promise<unknown> {
  let result: FetchResultLike;
  try {
    result = await api.request(method, path as PlatformPath, {
      ...(body === undefined ? {} : { body }),
      signal,
    });
  } catch (error) {
    // A cancellation stays one; any other transport failure is a `network` error.
    if (error instanceof ApiError) throw new AuthError({ kind: 'network', status: error.status });
    throw error;
  }
  if (result.error !== undefined || !result.response.ok) {
    throw toAuthError(result.error, result.response);
  }
  return result.data;
}

const text = (value: unknown): string | null =>
  typeof value === 'string' && value !== '' ? value : null;

/** The prefix of a setup code (ADR-0120 section 1). */
const CODE_PREFIX = 'wsetup_';

/**
 * The code as the card shows it (mockup `#bring-back`): groups of four from its end, the prefix
 * with what is left, so "wsetup_Q27HkRVn4x…" reads "wsetup_Q2 7HkR Vn4x …". Only for reading:
 * the code itself is what is copied.
 */
export function groupedCode(code: string): string {
  const start = code.startsWith(CODE_PREFIX) ? CODE_PREFIX.length : 0;
  const groups: string[] = [];
  let end = code.length;
  while (end - 4 > start) {
    groups.unshift(code.slice(end - 4, end));
    end -= 4;
  }
  groups.unshift(code.slice(0, end));
  return groups.join(' ');
}

function viewOf(data: unknown): MoveInView {
  const body = typeof data === 'object' && data !== null ? (data as Record<string, unknown>) : {};
  const state =
    typeof body['state'] === 'string' && STATES.has(body['state']) ? body['state'] : 'none';
  return {
    state: state as MoveInState,
    source: text(body['source']),
    // The server says `last_error`; a plain `error` is read the same way.
    error: text(body['last_error']) ?? text(body['error']),
  };
}

/** `GET /auth/setup/move-in`. */
export async function getMoveIn(api: PlatformApi, signal?: AbortSignal): Promise<MoveInView> {
  return viewOf(await call(api, 'GET', '/auth/setup/move-in', undefined, signal));
}

/** `POST /auth/setup/move-in`: starts the dialer. The code is shown once; it is not kept. */
export async function startMoveIn(
  api: PlatformApi,
  source: string,
  signal?: AbortSignal,
): Promise<string> {
  const data = await call(api, 'POST', '/auth/setup/move-in', { source }, signal);
  const code =
    typeof data === 'object' && data !== null ? text((data as { code?: unknown }).code) : null;
  if (code === null) throw new AuthError({ kind: 'other', status: 200 });
  return code;
}

/** `POST /auth/setup/move-in:stop`: stops the dialer; the answer is the view. */
export async function stopMoveIn(api: PlatformApi, signal?: AbortSignal): Promise<MoveInView> {
  return viewOf(await call(api, 'POST', '/auth/setup/move-in:stop', undefined, signal));
}

/**
 * The server's address as the dialer takes it: a bare name gets `https://`, anything else is sent
 * as typed; `null` for an empty field.
 */
export function sourceFrom(value: string): string | null {
  const typed = value.trim();
  if (typed === '') return null;
  return typed.includes('://') ? typed : `https://${typed}`;
}

const UNREACHABLE = 'Wrapt could not be reached on this computer. Check your connection.';
const SOMETHING_WRONG = 'Something went wrong. Try again.';

/** What a refused call says, in plain words. */
export function moveInMessage(error: unknown): string {
  if (!(error instanceof AuthError)) return SOMETHING_WRONG;
  switch (error.serverCode) {
    case 'not_local':
      return 'Wrapt cannot confirm that you are on the computer it runs on. Open it on that computer to bring a Wrapt back.';
    case 'admin_exists':
      return 'This Wrapt already has an administrator, so it cannot receive another one. Use a new Wrapt with nothing set up.';
    case 'dialer_active':
      return 'Another move to this computer is already running. Stop it first, then try again.';
    case 'invalid_source':
    case 'invalid_request':
      return 'Type the server’s address, such as https://wrapt.northwind.example.';
    case 'unavailable':
      return UNREACHABLE;
    default:
      if (error.kind === 'network' || error.kind === 'unavailable') return UNREACHABLE;
      if (error.kind === 'not_found') {
        return 'Setup is already finished on this Wrapt, so nothing can be brought back to it.';
      }
      return SOMETHING_WRONG;
  }
}
