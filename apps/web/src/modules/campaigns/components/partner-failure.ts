import { toApiError } from '@wrapt/api-client/query';
import { notify } from '@/shell/sdk';
import { actionErrorText } from './action-error';

/**
 * What every partner write does with a refusal: a 403 is also a toast (the viewer may only
 * read), and the words go to the caller's inline problem line.
 */
export function reportFailure(error: unknown, setProblem: (text: string) => void): void {
  if (toApiError(error).status === 403) notify({ title: actionErrorText(error) });
  setProblem(actionErrorText(error));
}

export const todayIso = (): string => new Date().toISOString().slice(0, 10);
