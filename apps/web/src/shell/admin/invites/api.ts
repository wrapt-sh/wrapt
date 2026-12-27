import { unwrap } from '@wrapt/api-client/query';
import type {
  CreateInviteBody,
  CreateInviteResponse,
  InviteView,
  ResendInviteResponse,
} from '@wrapt/api-client/platform';
import type { MutationOptions, PlatformApi } from '@/data/api';

/** `POST /api/v1/admin/invites`. The answer carries links that are shown once: never cache it. */
export async function createInvites(
  api: PlatformApi,
  body: CreateInviteBody,
  options?: MutationOptions,
): Promise<CreateInviteResponse> {
  return unwrap(
    await api.request<CreateInviteResponse>('POST', '/api/v1/admin/invites', { body, ...options }),
  );
}

/** `POST /api/v1/admin/invites/{id}:resend` without an email: the old link stops working. */
export async function resendInvite(
  api: PlatformApi,
  id: string,
  options?: MutationOptions,
): Promise<ResendInviteResponse> {
  return unwrap(
    await api.request<ResendInviteResponse>('POST', '/api/v1/admin/invites/{id}:resend', {
      pathParams: { id },
      body: { send_email: false },
      ...options,
    }),
  );
}

/** `POST /api/v1/admin/invites/{id}:revoke`. */
export async function revokeInvite(
  api: PlatformApi,
  id: string,
  options?: MutationOptions,
): Promise<InviteView> {
  return unwrap(
    await api.request<InviteView>('POST', '/api/v1/admin/invites/{id}:revoke', {
      pathParams: { id },
      ...options,
    }),
  );
}
