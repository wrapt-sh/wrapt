import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** `POST /api/v1/admin/users/{id}/password-reset-link`: the link, shown in this answer only. */
export type PasswordResetLink = Json<
  Paths['/api/v1/admin/users/{id}/password-reset-link']['post']['responses'][200]
>;

/**
 * Issues a reset link for a person (ADR-0120 sections 3 and 9; needs a recent sign-in). Nothing is
 * stored on the server, so the answer is never replayed: the caller keeps it only while the dialog
 * is open. `404` while password sign-in is off.
 */
export async function createResetLink(api: PlatformApi, id: string): Promise<PasswordResetLink> {
  return unwrap(
    await api.request<PasswordResetLink>('POST', '/api/v1/admin/users/{id}/password-reset-link', {
      pathParams: { id },
    }),
  );
}
