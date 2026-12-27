import { useMutation } from '@tanstack/react-query';
import { guardedMutationFn } from '@/shell/sdk';
import { refreshThreads } from '../context/write';

/**
 * A runner write: through the write guard, never retried (a refusal is shown at once and the
 * person retries), the threads data refetched after a success.
 */
export function useRunnerWrite<V, R>(run: (vars: V) => Promise<R>, onDone?: (result: R) => void) {
  return useMutation<R, Error, V>({
    mutationFn: guardedMutationFn(run),
    retry: false,
    onSuccess: (result) => {
      refreshThreads();
      onDone?.(result);
    },
  });
}
