import { toApiError } from '@wrapt/api-client/query';
import { notify } from '@/shell/sdk';
import type { Task } from '../types';
import { LinkFailed } from './use-task-actions';

const reasonOf = (error: unknown): string => {
  const api = toApiError(error instanceof LinkFailed ? error.cause : error);
  return api.problem?.detail ?? api.message;
};

/**
 * The task was created but linking it failed. The task stays; the toast offers a retry that
 * repeats only the failed link call, never `createTask`.
 */
export function notifyLinkFailure(created: Pick<Task, 'key'>, error: unknown): void {
  const failed = error instanceof LinkFailed ? error : undefined;
  const reason = reasonOf(error);
  notify({
    title: `Created ${created.key}, but could not link it: ${reason}`,
    ...(failed
      ? {
          action: {
            label: 'Retry link',
            onClick: () => {
              void failed.retry().then(
                () => {
                  notify({ title: `Linked ${created.key}` });
                },
                (retryError: unknown) => {
                  notify({
                    title: `Could not link ${created.key}`,
                    description: reasonOf(retryError),
                  });
                },
              );
            },
          },
        }
      : {}),
  });
}
