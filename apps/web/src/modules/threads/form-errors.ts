import { toApiError } from '@wrapt/api-client/query';
import { errorDetail } from './errors';

/** The `422` problem's field errors by JSON pointer (`/label` is `label`), first message each. */
export function fieldErrors(error: unknown): Record<string, string> {
  const out: Record<string, string> = {};
  for (const item of toApiError(error).problem?.errors ?? []) {
    const key = (item.pointer ?? '').replace(/^\//, '');
    if (key !== '' && out[key] === undefined) out[key] = item.message ?? item.code;
  }
  return out;
}

/** The message for a failed form submit: the server's detail, or `fallback`. */
export const submitError = (error: unknown, fallback: string): string =>
  errorDetail(error, fallback);
