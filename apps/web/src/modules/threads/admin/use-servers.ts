import type { RunnerServer } from '@wrapt/api-client/platform';
import { useMutation, useQuery } from '@tanstack/react-query';
import { guardedMutationFn, useStepUp } from '@/shell/sdk';
import { invalidateRunnerServers } from './invalidation';
import { runnerServerQuery } from './queries';

/** How often a server on its way up or down is read again. */
export const SERVER_POLL_MS = 3000;
/** How often a running temporary runner is read again, so its idle time and cost stay current. */
export const BURST_POLL_MS = 30_000;

/**
 * When a server is read again (cloud runners): every three seconds while it is `requested`,
 * `creating` or `destroying`, and while it is `running` with no pairing yet (its machine has not
 * announced itself); never otherwise, and not before the first answer. A temporary runner (OV5c)
 * is the exception to "stop once paired": it is read every 30 seconds while it runs, as its idle
 * time and its cost keep moving.
 */
export function serverPollInterval(server: RunnerServer | undefined): number | false {
  if (server === undefined) return false;
  switch (server.state) {
    case 'requested':
    case 'creating':
    case 'destroying':
      return SERVER_POLL_MS;
    case 'running':
      if (server.pairing == null) return SERVER_POLL_MS;
      return server.burst === true ? BURST_POLL_MS : false;
    default:
      return false;
  }
}

/**
 * When the list of servers is read again for the temporary runners it holds: the shortest wait of
 * any of them, and never when it holds none (an install without temporary runners asks for
 * nothing extra).
 */
export function burstListInterval(servers: readonly RunnerServer[] | undefined): number | false {
  const waits = (servers ?? [])
    .filter((server) => server.burst === true)
    .map(serverPollInterval)
    .filter((wait): wait is number => wait !== false);
  return waits.length === 0 ? false : Math.min(...waits);
}

/** One server, read again while it moves (TanStack's own `refetchInterval`, no timers here). */
export function useServerPoll(id: string) {
  return useQuery({
    ...runnerServerQuery(id),
    refetchInterval: (query) => serverPollInterval(query.state.data),
  });
}

/**
 * A cloud server write (create, purge, destroy, Helm token): through the write guard, never
 * retried, and the servers, runners and pairings refetched after a success. A missing recent
 * sign-in opens the step-up prompt: render `stepUpPrompt` in the dialog, and do not show
 * `error` while `stepUpRequired` is set.
 */
export function useServerWrite<V, R>(run: (vars: V) => Promise<R>, onDone?: (result: R) => void) {
  const stepUp = useStepUp();
  const mutation = useMutation<R, Error, V>({
    mutationFn: guardedMutationFn(run),
    retry: false,
    onSuccess: (result) => {
      stepUp.dismiss();
      void invalidateRunnerServers();
      onDone?.(result);
    },
    onError: (error) => {
      stepUp.handle(error);
    },
  });
  return { ...mutation, stepUpRequired: stepUp.required, stepUpPrompt: stepUp.prompt };
}
