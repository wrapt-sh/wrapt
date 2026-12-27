import { useMutation } from '@tanstack/react-query';
import { guardedMutationFn } from '@/data/write-guard';
import { projectErrorMessage } from './requests';

/**
 * One write of the project screens: guarded (offline and maintenance fail before sending), never
 * retried, with the message of its failure ready for an inline alert. Not optimistic: the screen
 * shows the server's answer after the reads are made again.
 */
export function useProjectWrite<V, R>(
  action: string,
  fn: (variables: V) => Promise<R>,
  onSuccess?: (result: R, variables: V) => void | Promise<void>,
) {
  const mutation = useMutation<R, Error, V>({
    mutationFn: guardedMutationFn(fn),
    retry: false,
    ...(onSuccess ? { onSuccess } : {}),
  });
  return {
    run: (variables: V) => {
      mutation.mutate(variables);
    },
    runAsync: mutation.mutateAsync,
    pending: mutation.isPending,
    error: mutation.isError ? projectErrorMessage(mutation.error, action) : undefined,
    rawError: mutation.isError ? mutation.error : undefined,
    reset: mutation.reset,
  };
}
