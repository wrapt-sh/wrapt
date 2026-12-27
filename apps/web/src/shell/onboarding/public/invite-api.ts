import type {
  InvitePreview,
  InviteRetry,
  InviteStartBody,
  InviteStartResponse,
  InviteState,
  Me,
} from '@wrapt/api-client/platform';
import { ApiError, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';

/**
 * The unauthenticated calls of the invite pages (ADR-0109): preview a token, start the Google
 * sign-in from a token or from the retry cookie, and read what the cookie holds. A `404` is an
 * answer here (no such invite, no cookie), so those calls return `null` instead of throwing.
 */

/** One way to accept the invite (OS6d): the password, or an enabled external provider. */
export interface InviteMethod {
  kind: 'password' | 'oidc';
  slug: string;
  display_name: string;
}

/** The preview as the server sends it: the shared type plus the enabled methods (OS6d). */
export type InvitePreviewWithMethods = InvitePreview & { methods?: InviteMethod[] };

/** `POST /auth/invite/preview`: the invite behind a token, or `null` when none matches. */
export async function previewInvite(
  api: PlatformApi,
  token: string,
  signal?: AbortSignal,
): Promise<InvitePreviewWithMethods | null> {
  try {
    return unwrap(
      await api.request<InvitePreviewWithMethods>('POST', '/auth/invite/preview', {
        body: { token },
        signal,
      }),
    );
  } catch (error) {
    if (error instanceof ApiError && error.kind === 'not_found') return null;
    throw error;
  }
}

/** `start` refused because the invite is not pending: the state the server names. */
export class InviteNotPendingError extends Error {
  readonly state: InviteState;
  constructor(state: InviteState) {
    super(`The invite is ${state}`);
    this.name = 'InviteNotPendingError';
    this.state = state;
  }
}

const NOT_PENDING: readonly InviteState[] = ['expired', 'redeemed', 'revoked'];

/**
 * `POST /auth/invite/start`: the Google authorization URL. `token` is omitted for the retry from
 * the cookie. A `409` with a closed state throws `InviteNotPendingError`; a `404` (no invite, no
 * cookie) returns `null`.
 */
export async function startInvite(
  api: PlatformApi,
  token?: string,
  signal?: AbortSignal,
  provider?: string,
): Promise<string | null> {
  // `provider` (a slug) is an additive field the shared body type does not name.
  const body: InviteStartBody & { provider?: string } = {
    ...(token === undefined ? {} : { token }),
    ...(provider === undefined ? {} : { provider }),
  };
  try {
    return unwrap(
      await api.request<InviteStartResponse>('POST', '/auth/invite/start', { body, signal }),
    ).authorization_url;
  } catch (error) {
    if (error instanceof ApiError) {
      if (error.kind === 'not_found') return null;
      if (error.kind === 'conflict') {
        // The problem's `state` extension is not part of the shared problem type.
        const state = (error.problem as { state?: unknown } | undefined)?.state;
        const closed = NOT_PENDING.find((s) => s === state);
        if (closed) throw new InviteNotPendingError(closed);
      }
    }
    throw error;
  }
}

/** `GET /auth/invite/retry`: the invite held by the retry cookie, or `null` without one. */
export async function loadInviteRetry(
  api: PlatformApi,
  signal?: AbortSignal,
): Promise<InviteRetry | null> {
  try {
    return unwrap(await api.request<InviteRetry>('GET', '/auth/invite/retry', { signal }));
  } catch (error) {
    if (error instanceof ApiError && error.kind === 'not_found') return null;
    throw error;
  }
}

/** The signed-in person's email from `GET /api/v1/me`, or `null` when not signed in or on any failure. */
export async function signedInEmail(
  api: PlatformApi,
  signal?: AbortSignal,
): Promise<string | null> {
  try {
    return unwrap(await api.request<Me>('GET', '/api/v1/me', { signal })).user.email;
  } catch {
    return null;
  }
}
