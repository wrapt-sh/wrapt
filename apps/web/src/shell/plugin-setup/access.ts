import type { DataClass } from '@wrapt/api-client/platform';
import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { createGrant } from '../admin/grants/grants';

/** Gives a person access to a data class; having it already is fine. */
export async function grantClass(
  api: PlatformApi,
  userId: string,
  dataClass: DataClass,
  reason: string,
): Promise<void> {
  try {
    await createGrant(api, { user_id: userId, data_class: dataClass, reason }, newIdempotencyKey());
  } catch (error) {
    if (!(error instanceof ApiError && error.kind === 'conflict')) throw error;
  }
}
