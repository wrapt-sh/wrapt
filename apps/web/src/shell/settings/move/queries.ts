import { ApiError, newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation, type UseMutationResult } from '@tanstack/react-query';
import type { PlatformApi } from '@/data/api';
import { auxQueryOptions, invalidateQueries } from '@/data/bound-queries';
import { guardedMutationFn } from '@/data/write-guard';
import { connect, type WriteResult } from '@/shell/integrations/api';
import { useShellServices } from '@/shell/services';
import {
  awaitComputer,
  connectServer,
  connectTarget,
  createServer,
  fetchDigitalOceanChoices,
  fetchPairedMachines,
  fetchReconnect,
  fetchServer,
  fetchTargets,
  isAwaiting,
  reconnectDone,
  reconnectTest,
  serverAction,
  SERVER_BUSY_STATES,
  deactivatePerson,
  decideThread,
  fetchChecks,
  fetchLinks,
  fetchMove,
  isRunning,
  moveAction,
  refreshLinks,
  switchOver,
  testProvider,
  type MoveAction,
  type MoveChecks,
  type MoveAwaiting,
  type MoveConnectBody,
  type MoveCreateServer,
  type MoveDecision,
  type MoveDigitalOceanChoices,
  type MovePairedMachine,
  type MoveReconnect,
  type MoveReconnectItem,
  type MoveServer,
  type MoveServerCreated,
  type MoveTargetOptions,
  type MoveLinks,
  type MoveProviderTest,
  type MoveView,
} from './api';

/** How often the page reads the attempt while a step runs. */
export const MOVE_POLL_MS = 2_000;

/**
 * The move as the server holds it. It is read again while a step is running (freeze, export,
 * upload, restore), so the progress moves without a click.
 *
 * Key: `['shell','aux','move']`.
 */
export const moveViewQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MoveView>({
    module: 'shell',
    name: 'move',
    fetch: (signal) => fetchMove(api, signal),
  }),
  staleTime: 0,
  refetchInterval: (query: { state: { data: MoveView | undefined } }): number | false =>
    isRunning(query.state.data) || isAwaiting(query.state.data) ? MOVE_POLL_MS : false,
});

/** How often a server on its way up or down is read again. */
export const MOVE_SERVER_POLL_MS = 3_000;

/** The choices of "Where should Wrapt go?". Key: `['shell','aux','move-targets']`. */
export const moveTargetsQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MoveTargetOptions>({
    module: 'shell',
    name: 'move-targets',
    fetch: (signal) => fetchTargets(api, signal),
  }),
  staleTime: 0,
});

/**
 * The paired machines and whether each can become Wrapt's home, asked live and never polled; the
 * page reads it again when it opens. Key: `['shell','aux','move-paired-machines']`.
 */
export const movePairedMachinesQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MovePairedMachine[]>({
    module: 'shell',
    name: 'move-paired-machines',
    fetch: (signal) => fetchPairedMachines(api, signal),
  }),
  staleTime: 0,
});

/** The regions and sizes of one DigitalOcean account. Key: `['shell','aux','move-do-choices',id]`. */
export const moveDigitalOceanChoicesQuery = (api: PlatformApi, connection: string) =>
  auxQueryOptions<MoveDigitalOceanChoices>({
    module: 'shell',
    name: 'move-do-choices',
    params: connection,
    fetch: (signal) => fetchDigitalOceanChoices(api, connection, signal),
  });

/** One server, read again every three seconds while it moves. Key: `['shell','aux','move-server',id]`. */
export const moveServerQuery = (api: PlatformApi, id: string) => ({
  ...auxQueryOptions<MoveServer>({
    module: 'shell',
    name: 'move-server',
    params: id,
    fetch: (signal) => fetchServer(api, id, signal),
  }),
  staleTime: 0,
  refetchInterval: (query: { state: { data: MoveServer | undefined } }): number | false =>
    query.state.data !== undefined && SERVER_BUSY_STATES.includes(query.state.data.state)
      ? MOVE_SERVER_POLL_MS
      : false,
});

/** What still holds the old address, after a move. Key: `['shell','aux','move-reconnect']`. */
export const moveReconnectQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MoveReconnect>({
    module: 'shell',
    name: 'move-reconnect',
    fetch: (signal) => fetchReconnect(api, signal),
  }),
  staleTime: 0,
});

/** The checks before Move now; only asked for in `draft`. Key: `['shell','aux','move-checks']`. */
export const moveChecksQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MoveChecks>({
    module: 'shell',
    name: 'move-checks',
    fetch: (signal) => fetchChecks(api, signal),
  }),
  staleTime: 0,
});

/** The one-time links, in `ready` only. Key: `['shell','aux','move-links']`. */
export const moveLinksQuery = (api: PlatformApi) => ({
  ...auxQueryOptions<MoveLinks>({
    module: 'shell',
    name: 'move-links',
    fetch: (signal) => fetchLinks(api, signal),
  }),
  staleTime: 0,
  gcTime: 0,
});

/** Reads the attempt, its checks and its links again. */
export function invalidateMove(api: PlatformApi): Promise<unknown[]> {
  return Promise.all([
    invalidateQueries({ queryKey: moveViewQuery(api).queryKey }),
    invalidateQueries({ queryKey: moveChecksQuery(api).queryKey }),
    invalidateQueries({ queryKey: moveLinksQuery(api).queryKey }),
    invalidateQueries({ queryKey: moveReconnectQuery(api).queryKey }),
  ]);
}

/**
 * One write of the move page: through the write guard, never retried, the move read again
 * afterwards. The page decides what a failure says (the step-up prompt or a sentence).
 */
function useMoveMutation<V, R>(
  fn: (api: PlatformApi, variables: V, key: string) => Promise<R>,
): UseMutationResult<R, Error, V> {
  const { api } = useShellServices();
  return useMutation<R, Error, V>({
    mutationFn: guardedMutationFn((variables: V) => fn(api, variables, newIdempotencyKey())),
    retry: false,
    onSettled: () => {
      void invalidateMove(api);
    },
  });
}

export const useConnect = () => useMoveMutation<MoveConnectBody, MoveView>(connectTarget);

/** `target:release`, `:start`, `:retry` and `:cancel`; the variable is the route. */
export const useMoveAction = () => useMoveMutation<MoveAction, MoveView>(moveAction);

export const useTestProvider = () => useMoveMutation<string, MoveProviderTest>(testProvider);

export const useDecideThread = () =>
  useMoveMutation<{ key: string; decision: MoveDecision }, unknown>((api, v, k) =>
    decideThread(api, v.key, v.decision, k),
  );

export const useDeactivate = () => useMoveMutation<string, unknown>(deactivatePerson);

export const useRefreshLinks = () =>
  useMoveMutation<undefined, MoveLinks>((api, _v, k) => refreshLinks(api, k));

export const useSwitch = () => useMoveMutation<boolean, MoveView>(switchOver);

export const useCreateServer = () =>
  useMoveMutation<MoveCreateServer, MoveServerCreated>(createServer);

/** `:connect` of an own server on the home network, with the fingerprint the admin typed. */
export const useServerConnect = () =>
  useMoveMutation<{ id: string; fingerprint: string }, MoveServer>((api, v, k) =>
    connectServer(api, v.id, v.fingerprint, k),
  );

/** `:destroy` or `:release` of one server. */
export const useServerAction = () =>
  useMoveMutation<{ id: string; action: 'destroy' | 'release' }, MoveServer>((api, v, k) =>
    serverAction(api, v.id, v.action, k),
  );

/** Where the DigitalOcean sign-in comes back to in Settings. */
export const MOVE_RETURN = '/settings/move';

/** Starts the DigitalOcean sign-in; the answer says where to send the person. */
export const useConnectDigitalOcean = () =>
  useMoveMutation<{ scope: 'org' | 'user'; returnTo: string }, WriteResult>((api, v, key) =>
    connect(api, { provider: 'digitalocean', scope_kind: v.scope, return_to: v.returnTo }, key),
  );

export const useAwaitComputer = () => useMoveMutation<string, MoveAwaiting>(awaitComputer);

export const useReconnectDone = () => useMoveMutation<string, MoveReconnectItem>(reconnectDone);

export const useReconnectTest = () =>
  useMoveMutation<string, { authorize_url: string }>(reconnectTest);

/** What the wait for a computer says when its 15 minutes ran out. */
export const REVERSE_EXPIRED = 'The 15 minutes ran out before the computer connected. Start again.';

/** One plain sentence per refusal the server gives (`reason` of a `409 conflict`). */
const REASONS: Readonly<Partial<Record<string, string>>> = {
  attempt_exists: 'A move is already in progress. Reload the page.',
  target_not_fresh:
    'That server is not new: it already has people or data. Use a server with nothing set up on it.',
  unknown_code: 'The server does not know that setup link. Copy the link again from the server.',
  target_older:
    'The server runs an older Wrapt than this computer. Update the server and connect again.',
  source_older:
    'The server runs a newer Wrapt than this computer and needs it to prove the setup link. Update this Wrapt and connect again.',
  bucket_prefix_mismatch:
    'The server stores its files under a different bucket prefix than this computer. Set the same prefix on both and connect again.',
  target_unreachable:
    'This computer could not reach the server. Check the address, and that the server is running.',
  bad_mac:
    'The server did not prove who it is. The setup link may be out of date: copy it again from the server.',
  bad_proof:
    'The server did not accept the proof of the setup link. Copy the link again from the server and connect again.',
  seal_key_missing:
    'The server has no seal key to receive the keys with. Set one on the server and connect again.',
  checks_failed: 'A check no longer passes. Review the checks and try again.',
  links_expiring:
    'A one-time link expires within 12 hours. Refresh the links, send the new ones, then switch.',
  wrong_state: 'The move is in a different state than this page shows. The page was reloaded.',
  move_server_unavailable:
    'This choice is not set up on this server: the operator still has to say where the Wrapt server files come from.',
  move_server_state: 'The server is not in a state that allows this. Reload and try again.',
  move_address_invalid:
    'That address is not valid. Type the name only, such as wrapt.example.com, with no https:// and no path. A server on your home network needs a private address or a .local name.',
  move_server_name_taken: 'A server with that name exists. Choose another name.',
  move_fingerprint_invalid:
    'That is not a fingerprint. Type the twelve letters and digits the new server printed, such as K7QF-2M9X-HD4P.',
  fingerprint_mismatch:
    'The server that answered at this address does not have that fingerprint. Nothing was sent. Check what you typed against what the new server printed. If it is the same, another machine is answering at this address: stop and check your network.',
  fingerprint_unavailable:
    'The server that answered did not show a fingerprint. Nothing was sent. If it runs an earlier Wrapt, update it; otherwise another machine is answering at this address.',
  fingerprint_needed:
    'Type the fingerprint the new server printed: Wrapt connects to a server on your home network only with it.',
  fingerprint_unchecked:
    'This move was connected before Wrapt checked the new server’s fingerprint. Cancel it, then create the server again.',
  move_reverse_expired: REVERSE_EXPIRED,
  cloud_unavailable: 'Creating servers here is not set up. Ask whoever runs this Wrapt.',
  cloud_connection_missing: 'Choose a DigitalOcean account, or connect one first.',
  cloud_connection_not_yours:
    'That DigitalOcean account belongs to someone else. Choose the company’s account or your own.',
  cloud_reauth_needed:
    'DigitalOcean no longer accepts this account. It needs to be connected again. Nothing was created.',
  cloud_rate_limited:
    'DigitalOcean says there were too many requests. Try again in a minute. Nothing was created.',
  cloud_unreachable:
    'Wrapt could not reach DigitalOcean. Nothing was created. Try again in a minute.',
};

/** The sentence for a failed move write; a sentence of its own for each refusal reason. */
export function moveErrorMessage(error: unknown, action: string): string {
  if (error instanceof ApiError) {
    const reason = error.problem?.reason;
    if (reason === 'cloud_refused')
      return error.problem?.detail ?? 'DigitalOcean refused the request. Nothing was created.';
    // The server names the plugin, and says how much room is missing.
    if ((reason === 'plugins' || reason === 'no_space') && error.problem?.detail)
      return error.problem.detail;
    const known = reason === undefined ? undefined : REASONS[reason];
    if (known !== undefined) return known;
    switch (error.kind) {
      case 'offline':
        return `Offline: couldn't ${action}. Nothing was sent.`;
      case 'maintenance':
        return `Read-only maintenance: couldn't ${action}. Nothing was sent.`;
      case 'forbidden':
        return `You can't ${action}.`;
      case 'validation':
        return 'That setup link is not valid. Copy it again from the server.';
      case 'rate_limited':
        return `Couldn't ${action}: too many requests. Try again in a moment.`;
      default:
        break;
    }
  }
  return `Couldn't ${action}. Try again.`;
}
