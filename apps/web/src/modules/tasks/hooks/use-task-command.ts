import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { guardedMutationFn, useWriteState } from '@/shell/sdk';

type Action = (key: string) => Promise<unknown>;

/** Variables retain the action's key across mutation retries. */
export function useTaskCommand() {
  const write = useWriteState();
  const mutation = useMutation({
    mutationFn: guardedMutationFn(({ action, key }: { action: Action; key: string }) =>
      action(key),
    ),
  });
  const error = mutation.error ? toApiError(mutation.error) : undefined;
  return {
    ...mutation,
    disabled: write.disabled || mutation.isPending,
    reason: write.label,
    detail: error?.problem?.detail ?? error?.message,
    execute: (action: Action, onSuccess?: () => void) => {
      if (write.disabled || mutation.isPending) return;
      mutation.mutate({ action, key: newIdempotencyKey() }, onSuccess ? { onSuccess } : undefined);
    },
  };
}
