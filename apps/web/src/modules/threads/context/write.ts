import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { guardedMutationFn, invalidateQueries, notify } from '@/shell/sdk';
import { errorDetail } from '../errors';
import { isThreadsRefreshTarget } from './refresh';
import { useStreamLive } from './use-stream-live';

/**
 * The threads data a write may have changed: the entity, the lists, the pool and the aux reads.
 * The chat history is skipped only when the caller says the realtime stream is live.
 */
export const refreshThreads = (streamLive = false): void => {
  void invalidateQueries({
    predicate: (query) => isThreadsRefreshTarget(query, { streamLive }),
  });
};

/**
 * A pane write: one `Idempotency-Key` per action, through the write guard. A failure is reported
 * as a notice with the server's detail; `onDone` runs after a success.
 */
export function usePaneWrite<V>(
  title: string,
  run: (vars: V, idempotencyKey: string) => Promise<unknown>,
  onDone?: () => void,
) {
  const streamLive = useStreamLive();
  return useMutation<unknown, Error, V>({
    mutationFn: guardedMutationFn((vars: V) => run(vars, newIdempotencyKey())),
    onSuccess: () => {
      refreshThreads(streamLive);
      onDone?.();
    },
    onError: (error) => {
      notify({ title, description: errorDetail(error, 'Try again.') });
    },
  });
}
