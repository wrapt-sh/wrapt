import { unwrap } from '@wrapt/api-client/query';
import type {
  AiPayerView,
  FirstInviteChecklist,
  PooledAcceptance,
  SetAiPayer,
} from '@wrapt/api-client/platform';
import type { PlatformApi } from '@/data/api';
import { moduleRequest } from '@/data/module-api';

/** `GET /api/v1/admin/first-invite`: the raw read; the query factory unwraps it. */
export const fetchFirstInvite = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<FirstInviteChecklist>('GET', '/api/v1/admin/first-invite', { signal });

/** `GET /api/v1/admin/ai-payer`: the choice, who made it, and what can be chosen. */
export const fetchAiPayer = (signal?: AbortSignal) =>
  moduleRequest<AiPayerView>('GET', '/api/v1/admin/ai-payer', { signal });

/**
 * `PATCH /api/v1/admin/ai-payer` (merge patch). `409 no_organization_seat` and
 * `409 not_available_yet` throw; recording a first pooled acceptance needs a recent sign-in
 * (`403 step_up_required`).
 */
export async function saveAiPayer(body: SetAiPayer, idempotencyKey: string): Promise<AiPayerView> {
  return unwrap(
    await moduleRequest<AiPayerView>('PATCH', '/api/v1/admin/ai-payer', { body, idempotencyKey }),
  );
}

/**
 * `GET /api/v1/threads/pool/pooled-acceptance` (administrators): the recorded acceptances, newest
 * first. The payer view joins only through the current choice, so after pooled -> company it
 * shows none even though the server reuses the recorded one; this read is how the screen knows.
 */
export const fetchPooledAcceptances = (signal?: AbortSignal) =>
  moduleRequest<PooledAcceptance[]>('GET', '/api/v1/threads/pool/pooled-acceptance', { signal });
