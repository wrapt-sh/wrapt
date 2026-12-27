import type { Paths } from '@wrapt/api-client/client';
import { ApiError, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import type { ProviderView } from '@/shell/setup/panel-api';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** `POST /api/v1/admin/auth-providers`: a generic OIDC provider, created disabled and without a secret. */
export type CreateProviderBody = Json<Paths['/api/v1/admin/auth-providers']['post']['requestBody']>;
/** `PATCH /api/v1/admin/auth-providers/{id}`: a merge patch; the issuer never changes. */
export type UpdateProviderBody = Json<
  Paths['/api/v1/admin/auth-providers/{id}']['patch']['requestBody']
>;
/** `GET /api/v1/admin/signup-requests`: people who asked to join, newest first. */
export type SignupRequestPage = Json<
  Paths['/api/v1/admin/signup-requests']['get']['responses'][200]
>;
export type SignupRequest = SignupRequestPage['items'][number];
/** The roles an approval can give. */
export type ApprovalRole = Json<
  Paths['/api/v1/admin/signup-requests/{id}:approve']['post']['requestBody']
>['role'];

/** The `If-Match` of a row revision: the ETag the server sends is the quoted number. */
const ifMatch = (revision: number): string => `"${String(revision)}"`;

export async function createProvider(
  api: PlatformApi,
  body: CreateProviderBody,
): Promise<ProviderView> {
  return unwrap(await api.request<ProviderView>('POST', '/api/v1/admin/auth-providers', { body }));
}

export async function updateProvider(
  api: PlatformApi,
  provider: Pick<ProviderView, 'id' | 'revision'>,
  body: UpdateProviderBody,
): Promise<ProviderView> {
  return unwrap(
    await api.request<ProviderView>('PATCH', '/api/v1/admin/auth-providers/{id}', {
      pathParams: { id: provider.id },
      body,
      ifMatch: ifMatch(provider.revision),
    }),
  );
}

/**
 * Sets or replaces the client secret. Write-only: the answer is the provider with `has_secret`,
 * never the secret. Needs a recent sign-in.
 */
export async function setProviderSecret(
  api: PlatformApi,
  provider: Pick<ProviderView, 'id' | 'revision'>,
  secret: string,
): Promise<ProviderView> {
  return unwrap(
    await api.request<ProviderView>('POST', '/api/v1/admin/auth-providers/{id}:setSecret', {
      pathParams: { id: provider.id },
      body: { secret },
      ifMatch: ifMatch(provider.revision),
    }),
  );
}

/** One check of a provider test, in the fixed order `discovery`, `issuer`, `endpoints`, `jwks`. */
export interface ProviderTestCheck {
  id: string;
  /** `pass`, `fail`, or `skipped` (an earlier check failed). */
  status: string;
  /** A closed code on failure; never remote text. */
  code?: string | null;
}

/** `POST /api/v1/admin/auth-providers:test`: a failed check is a result, not an error. */
export interface ProviderTestResult {
  ok: boolean;
  issuer_url: string;
  /** What to add to the provider's allowed redirect addresses; null without a slug. */
  redirect_uri: string | null;
  checks: ProviderTestCheck[];
}

/** A configured provider by id, or a draft by issuer (and the slug that shapes the redirect URI). */
export type ProviderTestBody = { provider_id: string } | { issuer_url: string; slug?: string };

/**
 * Tests a provider without signing anyone in. Hand-written until the generated client carries the
 * operation. The body has no secret field: the test reads public documents only. Needs a recent
 * sign-in (`step_up_required`).
 */
export async function testProvider(
  api: PlatformApi,
  body: ProviderTestBody,
): Promise<ProviderTestResult> {
  return unwrap(
    await api.request<ProviderTestResult>('POST', '/api/v1/admin/auth-providers:test', { body }),
  );
}

/** The page size the Requests card asks for (the server default, stated). */
export const REQUESTS_PAGE_SIZE = 50;

/** One page of the requests in one status, after `cursor` (the `next_cursor` of the page before). */
export const fetchSignupRequests = (
  api: PlatformApi,
  status: SignupRequest['status'],
  cursor: string | null,
  signal?: AbortSignal,
) =>
  api.request<SignupRequestPage>('GET', '/api/v1/admin/signup-requests', {
    signal,
    query: { status, limit: REQUESTS_PAGE_SIZE, cursor: cursor ?? undefined },
  });

export async function approveRequest(
  api: PlatformApi,
  id: string,
  role: ApprovalRole,
): Promise<void> {
  unwrap(
    await api.request<unknown>('POST', '/api/v1/admin/signup-requests/{id}:approve', {
      pathParams: { id },
      body: { role },
    }),
  );
}

export async function denyRequest(api: PlatformApi, id: string): Promise<void> {
  unwrap(
    await api.request<undefined>('POST', '/api/v1/admin/signup-requests/{id}:deny', {
      pathParams: { id },
    }),
  );
}

const hasReason = (error: unknown, reason: string): boolean =>
  error instanceof ApiError && error.kind === 'conflict' && error.problem?.reason === reason;

/** Turning the provider off would leave no way to sign in (`409 last_sign_in_method_instance`). */
export const isLastWayIn = (error: unknown): boolean =>
  hasReason(error, 'last_sign_in_method_instance');

/** `domain` or `approval` has no way to confirm an address (`409 verification_unavailable`). */
export const isVerificationUnavailable = (error: unknown): boolean =>
  hasReason(error, 'verification_unavailable');

/** The row changed since it was read (`412 version_conflict`). */
export const isStale = (error: unknown): boolean =>
  error instanceof ApiError && error.kind === 'version_conflict';

/** The server hides it from this person (`404`). */
export const isHidden = (error: unknown): boolean =>
  error instanceof ApiError && error.kind === 'not_found';
