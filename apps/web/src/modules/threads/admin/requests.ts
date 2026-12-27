import {
  newIdempotencyKey,
  toApiError,
  unwrap,
  type FetchResultLike,
} from '@wrapt/api-client/query';
import type {
  AllowedFor,
  CreateRunnerServer,
  CreateSkill,
  DestroyMode,
  HelmTokenInput,
  ImportSkill,
  LimaRunnerStatus,
  LimaSetupBody,
  PairMachineInput,
  PairingTokenInput,
  ProjectRunnerDefault,
  RunnerDefault,
  RunnerDiscovery,
  RunnerHelmToken,
  RunnerJoin,
  RunnerPairing,
  RunnerPairingToken,
  RunnerProfile,
  RunnerServer,
  ServerDestroyCheck,
  Skill,
  UpdateSkill,
} from '@wrapt/api-client/platform';
import { moduleRequest } from '@/shell/sdk';
import type { Setting } from './queries';

/*
 * The writes of the Admin sections Threads contributes (D11, D16.4): settings and the
 * removal of a pool account. Each takes the version the screen last read as an `If-Match`.
 */

const ifMatch = (version: number): string => `"${String(version)}"`;

/** `PATCH /api/v1/admin/settings/{key}` (merge-patch `{ value }`); `403 step_up_required` without a recent sign-in. */
export async function patchSetting(
  setting: Pick<Setting, 'key' | 'version'>,
  value: unknown,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Setting> {
  return unwrap(
    await moduleRequest<Setting>('PATCH', '/api/v1/admin/settings/{key}', {
      pathParams: { key: setting.key },
      body: { value },
      ifMatch: ifMatch(setting.version),
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/skills`; `409 skill_name_taken`, `422` with RFC 6901 pointers. */
export async function createSkill(
  body: CreateSkill,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Skill> {
  return unwrap(
    await moduleRequest<Skill>('POST', '/api/v1/threads/skills', { body, idempotencyKey }),
  );
}

/** `POST /api/v1/threads/skills:import`: the zip as base64 (at most 512 KiB decoded). */
export async function importSkill(
  body: ImportSkill,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Skill> {
  return unwrap(
    await moduleRequest<Skill>('POST', '/api/v1/threads/skills:import', { body, idempotencyKey }),
  );
}

/** `PATCH /api/v1/threads/skills/{id}`: the files become the next version (`If-Match`). */
export async function updateSkill(
  id: string,
  version: number,
  body: UpdateSkill,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Skill> {
  return unwrap(
    await moduleRequest<Skill>('PATCH', '/api/v1/threads/skills/{id}', {
      pathParams: { id },
      body,
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `DELETE /api/v1/threads/skills/{id}`: `204`; the skill leaves every skillset. */
export async function deleteSkill(
  id: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/threads/skills/{id}', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/threads/skills/{id}/versions/{version}:restore`: the old files as a new version. */
export async function restoreSkillVersion(
  id: string,
  skillVersion: number,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<Skill> {
  return unwrap(
    await moduleRequest<Skill>('POST', '/api/v1/threads/skills/{id}/versions/{version}:restore', {
      pathParams: { id, version: String(skillVersion) },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** `DELETE /api/v1/threads/pool/buckets/{id}` with `If-Match`: `204`; `409 bucket_in_use` while a lease is live. */
export async function removeBucket(
  id: string,
  version: number,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/threads/pool/buckets/{id}', {
      pathParams: { id },
      ifMatch: ifMatch(version),
      idempotencyKey,
    }),
  );
}

/** What `POST /api/v1/admin/runners` takes: a name, a kind and the reference names of its secrets. */
export interface NewRunner {
  name: string;
  kind: 'docker' | 'k8s';
  /** Setting to reference (`host` for docker, `kubeconfig` for k8s): `env:NAME`, `file:NAME` or `store:NAME`, never a value. */
  secret_refs?: Record<string, string>;
  /** The non-secret settings; counts are numbers. */
  config?: Record<string, string | number>;
}

/** `POST /api/v1/admin/runners`: created disabled; `409` for a taken name, `422` with RFC 6901 pointers. */
export async function createRunner(
  body: NewRunner,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerProfile> {
  return unwrap(
    await moduleRequest<RunnerProfile>('POST', '/api/v1/admin/runners', { body, idempotencyKey }),
  );
}

/** A merge patch of a profile: a `null` member removes the key. */
export interface RunnerChange {
  config?: Record<string, string | number | null>;
  secret_refs?: Record<string, string | null>;
  allowed_for?: AllowedFor;
}

/** `PATCH /api/v1/admin/runners/{name}` with `If-Match`; `409 runner_identity_changed` while a sandbox is pinned. */
export async function patchRunner(
  runner: Pick<RunnerProfile, 'name' | 'version'>,
  body: RunnerChange,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerProfile> {
  return unwrap(
    await moduleRequest<RunnerProfile>('PATCH', '/api/v1/admin/runners/{name}', {
      pathParams: { name: runner.name },
      body,
      ifMatch: ifMatch(runner.version),
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/admin/runners/{name}:enable`. `acknowledge` is sent only for a shared profile the
 * administrator has just acknowledged; a shared one needs a recent sign-in (`403 step_up_required`).
 */
export async function enableRunner(
  name: string,
  acknowledge: boolean,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerProfile> {
  return unwrap(
    await moduleRequest<RunnerProfile>('POST', '/api/v1/admin/runners/{name}:enable', {
      pathParams: { name },
      body: acknowledge ? { acknowledge: true } : {},
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runners/{name}:disable`: new starts stop; pinned sandboxes keep being served. */
export async function disableRunner(
  name: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerProfile> {
  return unwrap(
    await moduleRequest<RunnerProfile>('POST', '/api/v1/admin/runners/{name}:disable', {
      pathParams: { name },
      body: {},
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/admin/runners/{name}:drain` (OV4e): new threads stop choosing it, pinned threads
 * keep running and resume there. Idempotent; a recent sign-in; `409 runner_not_enabled` or
 * `runner_retired`.
 */
export async function drainRunner(
  name: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerProfile> {
  return unwrap(
    await moduleRequest<RunnerProfile>('POST', '/api/v1/admin/runners/{name}:drain', {
      pathParams: { name },
      body: {},
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/admin/runners/{name}:unpair` (OV4e): retires the runner for good and signs its
 * accounts out; a recent sign-in; `409 runner_in_use` while threads run on it, `runner_managed`
 * for the managed local runner. On an unpaired runner it only retries a failed sign-out.
 */
export async function unpairRunner(
  name: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerProfile> {
  return unwrap(
    await moduleRequest<RunnerProfile>('POST', '/api/v1/admin/runners/{name}:unpair', {
      pathParams: { name },
      body: {},
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runners:setDefault`: `null` stores an explicit "none"; needs a recent sign-in. */
export async function setDefaultRunner(
  name: string | null,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerDefault> {
  return unwrap(
    await moduleRequest<RunnerDefault>('POST', '/api/v1/admin/runners:setDefault', {
      body: { name },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runners:setProjectDefault`: the project by slug; `null` removes its default. */
export async function setProjectDefaultRunner(
  project: string,
  name: string | null,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<ProjectRunnerDefault> {
  return unwrap(
    await moduleRequest<ProjectRunnerDefault>('POST', '/api/v1/admin/runners:setProjectDefault', {
      body: { project, name },
      idempotencyKey,
    }),
  );
}

/**
 * `PATCH /api/v1/admin/runners/{name}/secrets/{secret}` (merge-patch `{ value }`): stores or rotates
 * a `store:{secret}` value, `204`. Write only; no `If-Match`. The value is sent unchanged (no trim,
 * line breaks kept) and is never returned. `403 step_up_required` without a recent sign-in.
 */
export async function setRunnerSecret(
  runner: string,
  secret: string,
  value: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('PATCH', '/api/v1/admin/runners/{name}/secrets/{secret}', {
      pathParams: { name: runner, secret },
      body: { value },
      idempotencyKey,
    }),
  );
}

/** `DELETE /api/v1/admin/runners/{name}/secrets/{secret}`: `204`, also when none was set; step-up. */
export async function deleteRunnerSecret(
  runner: string,
  secret: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<void> {
  unwrap(
    await moduleRequest<undefined>('DELETE', '/api/v1/admin/runners/{name}/secrets/{secret}', {
      pathParams: { name: runner, secret },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runner-pairings:discover`: the machines that answered on this network (none in a container). */
export async function discoverMachines(): Promise<RunnerDiscovery> {
  return unwrap(
    await moduleRequest<RunnerDiscovery>('POST', '/api/v1/admin/runner-pairings:discover', {
      body: {},
    }),
  );
}

/**
 * `POST /api/v1/admin/runner-pairings`: pairs a machine that shows a code. A pending pairing, not
 * an enabled runner; `422 pairing_code_invalid`, `429 rate_limited`, `502 machine_unreachable`,
 * `409 runner_identity_changed` or `conflict`, `503 pairing_unavailable`; step-up.
 */
export async function pairMachine(
  body: PairMachineInput,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerPairing> {
  return unwrap(
    await moduleRequest<RunnerPairing>('POST', '/api/v1/admin/runner-pairings', {
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runner-pairing-tokens`: a one-time token and what to paste on a server; step-up. */
export async function createPairingToken(
  body: PairingTokenInput = {},
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerPairingToken> {
  return unwrap(
    await moduleRequest<RunnerPairingToken>('POST', '/api/v1/admin/runner-pairing-tokens', {
      body,
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runner-pairings/{id}:confirm` with the fingerprint that was shown; step-up. */
export async function confirmPairing(
  id: string,
  fingerprint: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerPairing> {
  return unwrap(
    await moduleRequest<RunnerPairing>('POST', '/api/v1/admin/runner-pairings/{id}:confirm', {
      pathParams: { id },
      body: { fingerprint },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runner-pairings/{id}:cancel`: a pending pairing ends; step-up. */
export async function cancelPairing(
  id: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerPairing> {
  return unwrap(
    await moduleRequest<RunnerPairing>('POST', '/api/v1/admin/runner-pairings/{id}:cancel', {
      pathParams: { id },
      body: {},
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/admin/runner-servers` (cloud runners): records a server and asks the provider for
 * it. `202` with state `requested` while the provider has not answered, `201` otherwise; for AWS
 * the answer carries `aws_link` once (it holds the one-time token). `409 conflict` for a name in
 * use, `409 stable_address_needed`, `cloud_connection_missing` or `cloud_reauth_needed`,
 * `403 cloud_connection_not_yours`, `422 cloud_refused` with the provider's message,
 * `429 cloud_rate_limited`, `502 cloud_unreachable`, `503 cloud_unavailable`; step-up.
 */
export async function createRunnerServer(
  body: CreateRunnerServer,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerServer> {
  return unwrap(
    await moduleRequest<RunnerServer>('POST', '/api/v1/admin/runner-servers', {
      body,
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/admin/lima-runner:setup`: `202` with the status while the server runs the steps.
 * `409` with the reasons (not possible here), `lima_runner_busy` or `lima_runner_on`; `422` for
 * sizes out of range; `403 step_up_required` without a recent sign-in.
 */
export async function setupLimaRunner(
  body: LimaSetupBody,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<LimaRunnerStatus> {
  return unwrap(
    await moduleRequest<LimaRunnerStatus>('POST', '/api/v1/admin/lima-runner:setup', {
      body,
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/admin/runner-servers/{id}:purge`: releases the kept workspaces and snapshots of
 * finished threads the caller may open, then answers with the check again; step-up. The route
 * takes no `Idempotency-Key`.
 */
export async function purgeRunnerServer(id: string): Promise<ServerDestroyCheck> {
  return unwrap(
    await moduleRequest<ServerDestroyCheck>('POST', '/api/v1/admin/runner-servers/{id}:purge', {
      pathParams: { id },
      body: {},
    }),
  );
}

/**
 * `POST /api/v1/admin/runner-servers/{id}:destroy`: `provider` deletes the server at DigitalOcean,
 * `manual` releases it for the person to delete (the only mode for AWS). Retires every runner it
 * serves. `409 server_in_use` (the check is in the problem) while anything remains,
 * `403 cloud_connection_not_yours` for another person's DigitalOcean account; step-up.
 */
export async function destroyRunnerServer(
  id: string,
  mode: DestroyMode,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerServer> {
  return unwrap(
    await moduleRequest<RunnerServer>('POST', '/api/v1/admin/runner-servers/{id}:destroy', {
      pathParams: { id },
      body: { mode },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/runner-pairing-tokens:helm`: a one-time token and the Helm line for a cluster; step-up. */
export async function createHelmToken(
  body: HelmTokenInput = {},
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerHelmToken> {
  return unwrap(
    await moduleRequest<RunnerHelmToken>('POST', '/api/v1/admin/runner-pairing-tokens:helm', {
      body,
      idempotencyKey,
    }),
  );
}

/**
 * `POST /api/v1/admin/runner-pairing-tokens/{id}:address`: the address Wrapt dials for a server
 * made without a stable address (`host` or `host:port`, port 8097 when none), then the join as it
 * stands (`waiting`). Setting it again replaces it. `404` unknown token, `409 conflict` for a token
 * that was used or has expired or a server whose address Wrapt reads itself, `422` for an address
 * that is not a host; step-up.
 */
export async function setJoinAddress(
  id: string,
  address: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<RunnerJoin> {
  return unwrap(
    await moduleRequest<RunnerJoin>('POST', '/api/v1/admin/runner-pairing-tokens/{id}:address', {
      pathParams: { id },
      body: { address },
      idempotencyKey,
    }),
  );
}

/**
 * Where the DigitalOcean sign-in returns the person: `/admin/runners`, which the admin screen sends
 * to Admin > Runners. The callback adds `oauth`, `provider` and `connection` (or `reason`), and the
 * Runners section opens Add a machine on its DigitalOcean choice.
 */
const DIGITALOCEAN_RETURN = '/admin/runners';

/** What the OAuth connect and reconnect answer with `202`. */
interface AuthorizeStart {
  authorize_url: string;
}

/** The sign-in address of a connect answer; anything else is a failure the screen shows as one. */
function authorizeUrl(result: FetchResultLike): string {
  if (result.error !== undefined || !result.response.ok) throw toApiError(result);
  const data = result.data;
  if (
    result.response.status === 202 &&
    typeof data === 'object' &&
    data !== null &&
    typeof (data as Partial<AuthorizeStart>).authorize_url === 'string'
  )
    return (data as AuthorizeStart).authorize_url;
  throw toApiError(result);
}

/**
 * `POST /api/v1/integrations/connections:connect` for DigitalOcean: `202` with where to send the
 * person to sign in. The company's account (`org`) or the person's own (`user`). The screen assigns
 * `window.location` to the address.
 */
export async function connectDigitalOcean(
  scope: 'org' | 'user',
  idempotencyKey: string = newIdempotencyKey(),
): Promise<string> {
  return authorizeUrl(
    await moduleRequest('POST', '/api/v1/integrations/connections:connect', {
      body: { provider: 'digitalocean', scope_kind: scope, return_to: DIGITALOCEAN_RETURN },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/integrations/connections/{id}:connect`: signs in to an account that needs connecting again. */
export async function reconnectDigitalOcean(
  connectionId: string,
  idempotencyKey: string = newIdempotencyKey(),
): Promise<string> {
  return authorizeUrl(
    await moduleRequest('POST', '/api/v1/integrations/connections/{id}:connect', {
      pathParams: { id: connectionId },
      body: { return_to: DIGITALOCEAN_RETURN },
      idempotencyKey,
    }),
  );
}

/** `POST /api/v1/admin/lima-runner:disable`: `202` stopping, `200` when already off; step-up. */
export async function disableLimaRunner(
  idempotencyKey: string = newIdempotencyKey(),
): Promise<LimaRunnerStatus> {
  return unwrap(
    await moduleRequest<LimaRunnerStatus>('POST', '/api/v1/admin/lima-runner:disable', {
      body: {},
      idempotencyKey,
    }),
  );
}
