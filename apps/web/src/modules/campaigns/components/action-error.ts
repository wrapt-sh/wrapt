import { toApiError } from '@wrapt/api-client/query';
import { guardOf, moduleCodeOf } from '../api';
import { ERROR_MESSAGE, guardMessage } from '../model';

/** The words of a refused action: a guard line, a known module code, or the server's message. */
export function actionErrorText(error: unknown): string {
  const e = toApiError(error);
  const code = moduleCodeOf(e);
  if (e.status === 403 && code !== 'campaigns.not_admin')
    return 'You can view this campaign but not change it.';
  if (code === 'campaigns.guard_failed') {
    const guard = guardOf(e);
    if (guard) return guardMessage(guard);
  }
  return (code !== undefined ? ERROR_MESSAGE[code] : undefined) ?? e.message;
}
