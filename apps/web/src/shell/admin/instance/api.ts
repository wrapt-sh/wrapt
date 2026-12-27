import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import type { SetupStep } from '@/shell/setup/api';

/**
 * `POST /admin/instance/steps/{id}:dismiss` and `:reopen`. A required step cannot be dismissed
 * (`409 conflict`); a step that is done stays done. Both need an administrator.
 */
export async function changeStep(
  api: PlatformApi,
  id: string,
  action: 'dismiss' | 'reopen',
  idempotencyKey: string,
): Promise<SetupStep> {
  const path =
    action === 'dismiss'
      ? '/api/v1/admin/instance/steps/{id}:dismiss'
      : '/api/v1/admin/instance/steps/{id}:reopen';
  return unwrap(await api.request<SetupStep>('POST', path, { pathParams: { id }, idempotencyKey }));
}
