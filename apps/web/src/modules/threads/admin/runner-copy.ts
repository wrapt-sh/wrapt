import type {
  RunnerJoinState,
  RunnerServerPairing,
  ServerProvider,
  ServerState,
} from '@wrapt/api-client/platform';
import { toApiError } from '@wrapt/api-client/query';
import { errorDetail, problemReason } from '../errors';

/**
 * What an administrator accepts with a runner whose threads share one Docker. Wrapt cannot tell
 * whether a paired machine is the one it runs on itself, so the second sentence is always there.
 */
export const SHARED_RISK =
  'Threads of different people share this backend, so one can reach another’s data. If Wrapt itself runs on this machine, an agent that breaks out of its container also reaches Wrapt’s data and keys.';

/** Why a choice needs Wrapt on a server with a stable address (the server's `stable_address_needed`). */
export const NEEDS_ADDRESS = 'Needs Wrapt on a server with its own address.';

/**
 * The words for a refused runner write (OS4b-2, ADR-0117 section 5): the typed refusals of the
 * runner admin API in plain language, `fallback` for anything else. The reason is the problem's
 * `reason` extension, or its `code`.
 */
export function runnerRefusal(error: unknown, fallback: string): string {
  const api = toApiError(error);
  if (api.kind === 'version_conflict') return 'This runner changed; try again';
  switch (problemReason(error) ?? api.code) {
    case 'runner_unconfigured':
      return 'No runner is ready, so a thread could not start. Enable a runner and make it the default.';
    case 'runner_identity_changed':
      return 'This change would point the runner at another backend while a sandbox still runs on it. Wait for those threads to finish, or create a new runner.';
    case 'acknowledgement_required':
      return 'Acknowledge that threads of different people share this backend, then enable the runner.';
    case 'runner_not_allowed':
      return 'This person may not start threads on that runner.';
    case 'pairing_code_invalid':
      return 'That code is wrong or has expired. Check the code the machine shows now.';
    case 'rate_limited':
      return 'Too many tries. Wait a minute and try again.';
    case 'machine_unreachable':
      return 'Wrapt could not reach that machine. Check the address and that the machine is on.';
    case 'pairing_unavailable':
      return 'Pairing needs the address runners use to reach Wrapt. Set [threads.pairing] core_url on the server.';
    case 'fingerprint_mismatch':
      return 'The fingerprint changed since you looked at it. Close this and open the pairing again.';
    case 'pairing_not_pending':
      return 'This pairing is already confirmed or ended.';
    case 'runner_unconfirmed':
      return 'Confirm the machine’s fingerprint first, then enable the runner.';
    case 'paired_host_refused':
      return 'A paired machine cannot run threads on its own host. Use Docker or Lima on it.';
    case 'paired_kind_refused':
      return 'A paired machine can serve only Docker or Lima runners.';
    case 'runner_in_use':
      // The server counts the threads: "Drain it first: 2 threads are running".
      return api.problem?.detail ?? 'Drain it first: threads are running on it.';
    case 'runner_managed':
      return 'This is the managed local runner. It has its own switch, so it cannot be unpaired here.';
    case 'runner_retired':
      return 'This runner was unpaired. It cannot be changed any more.';
    case 'runner_not_enabled':
      return 'Only an enabled runner can drain. Enable it first.';
    default:
      return errorDetail(error, fallback);
  }
}

/**
 * The words for a refused pairing write (OV4b): the pairing refusals of `runnerRefusal`, and a
 * changed backend read for what it means here, a machine that serves another Docker daemon.
 */
export function pairingRefusal(error: unknown, fallback: string): string {
  if ((problemReason(error) ?? toApiError(error).code) === 'runner_identity_changed')
    return 'That machine serves another Docker daemon than the runner it should replace. Pick the right runner, or keep it as a new runner.';
  return runnerRefusal(error, fallback);
}

/**
 * The words for a refused secret write (OS4b-5): the cause in plain language, never the value.
 * A missing recent sign-in is handled by the step-up prompt before this is asked.
 */
export function secretRefusal(error: unknown, fallback: string): string {
  switch (toApiError(error).kind) {
    case 'not_found':
      return 'This runner no longer exists. Close the drawer and reload the list.';
    case 'forbidden':
      return 'Only administrators can change runner secrets.';
    case 'offline':
      return 'You are offline. Nothing was changed.';
    case 'network':
      return 'Could not reach the server. The change may or may not have been saved; reload the list to check.';
    default:
      return errorDetail(error, fallback);
  }
}

const NAME_RULE = 'Use lowercase letters, digits and dashes, starting with a letter (up to 40).';

/**
 * The words for a refused cloud server write (creating, purging, destroying, unpairing a runner
 * of a server): the typed refusals in the mockup's sentences, `fallback` for anything else. The
 * code is the problem's `reason` extension, or its `code`; a name the server refuses with `422`
 * carries a `/name` pointer.
 */
export function serverRefusal(error: unknown, fallback: string): string {
  const api = toApiError(error);
  const detail = api.problem?.detail;
  switch (problemReason(error) ?? api.code) {
    case 'cloud_unavailable':
      return detail ?? 'Creating servers here is not set up. Ask whoever runs this Wrapt.';
    case 'stable_address_needed':
      return NEEDS_ADDRESS;
    case 'cloud_connection_missing':
      return 'Choose a DigitalOcean account, or connect one first.';
    case 'cloud_connection_not_yours':
      return 'That DigitalOcean account belongs to someone else. Choose the company’s account or your own.';
    case 'cloud_reauth_needed':
      return 'DigitalOcean no longer accepts this account. It needs to be connected again. Nothing was created.';
    case 'cloud_refused':
      return detail ?? 'DigitalOcean refused the request. Nothing was created.';
    case 'cloud_rate_limited':
      return 'DigitalOcean says there were too many requests. Try again in a minute. Nothing was created.';
    case 'cloud_unreachable':
      return 'Wrapt could not reach DigitalOcean. Nothing was created. Try again in a minute.';
    case 'server_in_use':
      // The server counts what remains: "2 threads still hold work here".
      return (
        detail ??
        'Work is still held on this server. End the threads and purge the kept work first.'
      );
    case 'server_state':
      return 'The server is not in a state that allows this. Reload and try again.';
    case 'conflict':
    case 'runner_name_taken':
      return 'A runner with that name exists. Choose another name.';
    default:
      if (api.problem?.errors?.some((e) => e.pointer === '/name') === true) return NAME_RULE;
      return runnerRefusal(error, fallback);
  }
}

/**
 * The pill of a server (mockup `crStatePill`): where it is in its life. A running server whose
 * machine has made no pairing yet is "Not paired". A released server is one the person deletes
 * at its provider, named by `provider`.
 */
export function serverStateLabel(
  state: ServerState,
  pairing?: RunnerServerPairing | null,
  provider?: ServerProvider,
): string {
  switch (state) {
    case 'requested':
    case 'creating':
      return 'Creating';
    case 'running':
      return pairing == null ? 'Not paired' : 'Running';
    case 'gone':
      return 'Deleted outside Wrapt';
    case 'failed':
      return 'Not created';
    case 'destroying':
      return 'Destroying';
    case 'destroyed':
      return 'Destroyed';
    case 'released':
      return provider === 'aws' ? 'Delete the stack in AWS' : 'Delete the droplet in DigitalOcean';
  }
}

/**
 * The line under the address field for where Wrapt's attempt to reach a waiting server stands
 * (mockup `lsAddrStep`). `address` is `host:port` as the server keeps it.
 */
export function joinLine(state: RunnerJoinState, address: string): string {
  switch (state) {
    case 'waiting':
      return `Connecting to ${address}…`;
    case 'unreachable':
      return `Wrapt cannot reach ${address} yet. The server may still be installing the runner; Wrapt keeps trying until the link expires.`;
    case 'refused':
      return `Something else answered at ${address}. Check the address.`;
    case 'joined':
      return `Connected to ${address}. Waiting for the runner to pair.`;
    case 'expired':
      return 'The link expired before the server paired. Destroy it and create a new one.';
  }
}

/**
 * The words for a refused server address: the server's own sentence (a used or expired token, a
 * server whose address Wrapt reads itself, or what is wrong with the address, from the `/address`
 * field), `fallback` for anything else.
 */
export function addressRefusal(error: unknown, fallback: string): string {
  const api = toApiError(error);
  const field = api.problem?.errors?.find((e) => e.pointer === '/address')?.message;
  if (field !== undefined) return field;
  if (api.kind === 'not_found') return 'This server was not found. Create the server again.';
  return errorDetail(error, fallback);
}
