import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import {
  guardedMutationFn,
  invalidateQueries,
  notify,
  useOptimisticPatch,
  useWriteState,
} from '@/shell/sdk';
import { threadQuery } from '../api';
import { isThreadsRefreshTarget } from '../context/refresh';
import { useStreamLive } from '../context/use-stream-live';
import { errorDetail } from '../errors';
import {
  acceptHandover,
  declineHandover,
  finishThread,
  patchThread,
  requestHandover,
  resumeThread,
  retryThread,
  stopThread,
  switchDriver,
  suspendThread,
} from '../requests';
import type { Autonomy, Effort, SwitchDriver, Thread } from '../types';

/*
 * The writes of the thread view (AG6b D10). Each user action makes one `Idempotency-Key`; verbs
 * that carry `If-Match` send the version the screen shows. A 412 means the thread changed: the
 * screen refetches and says so. Everything goes through the SDK's write guard.
 */

export const CHANGED_TITLE = 'This thread changed; try again';

/**
 * The threads data a write may have changed: the entity, the lists, the pool and the aux reads.
 * The chat history is skipped only while the realtime stream is live.
 */
const refresh = (streamLive = false): void => {
  void invalidateQueries({
    predicate: (query) => isThreadsRefreshTarget(query, { streamLive }),
  });
};

/** The notice for a refused write; a 412 is the "changed" notice (after refetching). */
export function reportFailure(title: string, error: unknown, streamLive = false): void {
  if (toApiError(error).kind === 'version_conflict') {
    refresh(streamLive);
    notify({ title: CHANGED_TITLE });
    return;
  }
  notify({ title, description: errorDetail(error, 'Try again.') });
}

type Run = (idempotencyKey: string) => Promise<Thread>;

export function useThreadActions(thread: Pick<Thread, 'key' | 'version'>) {
  const queryClient = useQueryClient();
  const writeState = useWriteState();
  const streamLive = useStreamLive();
  const { key } = thread;
  /** The version read last (a verb sent a moment after a refresh must carry the new one). */
  const version = (): number =>
    queryClient.getQueryData<Thread>(threadQuery(key).queryKey)?.version ?? thread.version;

  const mutation = useMutation<Thread, Error, { run: Run }>({
    mutationFn: guardedMutationFn((vars: { run: Run }) => vars.run(newIdempotencyKey())),
    onSuccess: () => {
      refresh(streamLive);
    },
  });
  /** Runs a write; its failure is reported with `title` unless the caller handles it. */
  const act = (title: string, run: Run, options: { quiet?: boolean } = {}): Promise<Thread> =>
    mutation.mutateAsync({ run }).catch((error: unknown) => {
      if (options.quiet !== true) reportFailure(title, error, streamLive);
      throw error;
    });
  /** `act` for a fire-and-forget menu item. */
  const fire = (title: string, run: Run): void => {
    act(title, run).catch(() => undefined);
  };

  const driver = useMutation<undefined, Error, SwitchDriver>({
    // Keep clicks in order until the server has queued each switch. The handoff itself can wait.
    scope: { id: `switchDriver:${key}` },
    mutationFn: guardedMutationFn(async (body: SwitchDriver) => {
      await switchDriver(key, body, newIdempotencyKey());
      return undefined;
    }),
    // A 204 changes `driver` on the server; the screen reads the thread again.
    onSuccess: () => {
      refresh(streamLive);
    },
  });

  const patch = useOptimisticPatch<Thread>(key, {
    module: 'threads',
    collection: 'threads',
    patch: (body, context) => patchThread(key, body, context.idempotencyKey, version()),
  });

  return {
    writeState,
    pending: mutation.isPending || patch.isPending || driver.isPending,
    /** Moves the agent; `onFailed` runs, after the notice, when the server refuses (OS5c-3 D1). */
    switchDriver: (body: SwitchDriver, options: { onFailed?: () => void } = {}) => {
      driver.mutate(body, {
        onError: (error) => {
          reportFailure('Could not switch the driver', error, streamLive);
          options.onFailed?.();
        },
      });
    },
    suspend: () => {
      fire('Could not suspend the thread', (k) => suspendThread(key, version(), k));
    },
    resume: () => {
      fire('Could not resume the thread', (k) => resumeThread(key, version(), k));
    },
    retry: () => {
      fire('Could not retry the thread', (k) => retryThread(key, version(), k));
    },
    stop: () => act('Could not stop the thread', (k) => stopThread(key, version(), k)),
    /** The dialog shows a 409 itself, so a failure is not reported here except a 412. */
    finish: (result: string, force: boolean) =>
      act(
        'Could not finish the thread',
        (k) =>
          finishThread(
            key,
            version(),
            { ...(result ? { result } : {}), ...(force ? { force } : {}) },
            k,
          ),
        { quiet: true },
      ).catch((error: unknown) => {
        if (toApiError(error).kind === 'version_conflict') reportFailure('', error, streamLive);
        throw error;
      }),
    handover: (to: string) =>
      act('Could not hand the thread over', (k) => requestHandover(key, { to }, k), {
        quiet: true,
      }),
    acceptHandover: () =>
      act('Could not accept the handover', (k) => acceptHandover(key, k), { quiet: true }),
    declineHandover: () => {
      fire('Could not answer the handover', (k) => declineHandover(key, k));
    },
    keepAwake: (hours: number | null) => {
      patch.mutate(
        {
          keep_awake_until:
            hours === null ? null : new Date(Date.now() + hours * 3_600_000).toISOString(),
        },
        { body: { keep_awake_hours: hours ?? 0 } },
      );
    },
    /** THR-FR-30: the permission mode of the thread (owner and administrators). */
    setAutonomy: (value: Autonomy) => {
      patch.mutate({ autonomy: value });
    },
    /**
     * TC4: the model, reasoning effort and fast mode of the thread, applied from the next turn.
     * An effort of `null` goes back to the model's own default (OS5b-1 D5).
     */
    setModel: (value: { model?: string; effort?: Effort | null; fast?: boolean }) => {
      patch.mutate(value);
    },
    setPrivate: (value: boolean) => {
      patch.mutate({ private: value });
    },
  };
}
