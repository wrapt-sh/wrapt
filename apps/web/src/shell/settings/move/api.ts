import type { Paths } from '@wrapt/api-client/client';
import { unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** `GET /api/v1/admin/move`: the mode, the current attempt and, once moved, where to. */
export type MoveView = Json<Paths['/api/v1/admin/move']['get']['responses'][200]>;
export type MoveAttempt = NonNullable<MoveView['attempt']>;
export type MoveAttemptState = MoveAttempt['state'];
export type MoveStep = MoveAttempt['steps'][number];
export type MoveStepName = MoveStep['step'];

/** `GET /api/v1/admin/move/checks`: everything the page shows before Move now. */
export type MoveChecks = Json<Paths['/api/v1/admin/move/checks']['get']['responses'][200]>;
export type MovePerson = MoveChecks['sign_in']['people'][number];
export type MoveProvider = MoveChecks['sign_in']['providers'][number];
export type MoveMethod = MovePerson['current'][number];
export type MoveHostThread = MoveChecks['worktree']['threads'][number];
export type MoveKey = MoveChecks['keys']['items'][number];

export type MoveProviderTest = Json<
  Paths['/api/v1/admin/move/providers/{id}:test']['post']['responses'][200]
>;
export type MoveLinks = Json<Paths['/api/v1/admin/move/links']['get']['responses'][200]>;
export type MoveLink = MoveLinks['links'][number];
export type MoveConnectBody = Json<
  Paths['/api/v1/admin/move/target:connect']['post']['requestBody']
>;
export type MoveDecision = 'end' | 'leave_suspended';

/** `GET /api/v1/admin/move/targets`: the choices of "Where should Wrapt go?" (OV4g). */
export type MoveTargetOptions = Json<Paths['/api/v1/admin/move/targets']['get']['responses'][200]>;
export type MoveTargetChoice = MoveTargetOptions['choices'][number];
export type MoveChoiceKind = MoveTargetChoice['choice'];
export type MoveCloudConnection = NonNullable<
  MoveTargetOptions['digitalocean']
>['connections'][number];

export type MoveDigitalOceanChoices = Json<
  Paths['/api/v1/admin/move/servers/digitalocean/choices']['get']['responses'][200]
>;
export type MoveCreateServer = Json<Paths['/api/v1/admin/move/servers']['post']['requestBody']>;
export type MoveServerAddress = MoveCreateServer['address'];
export type MoveServerCreated = Json<Paths['/api/v1/admin/move/servers']['post']['responses'][201]>;
export type MoveServer = Json<Paths['/api/v1/admin/move/servers/{id}']['get']['responses'][200]>;
export type MoveAwaiting = Json<Paths['/api/v1/admin/move/target:await']['get']['responses'][200]>;
export type MoveReconnect = Json<Paths['/api/v1/admin/move/reconnect']['get']['responses'][200]>;
export type MoveReconnectItem = MoveReconnect['items'][number];
export type MoveRunnerFollow = MoveReconnect['runners'][number];

/** `GET /api/v1/admin/move/paired-machines`: the machines that can become Wrapt's home (OV4g2). */
export type MovePairedMachine = Json<
  Paths['/api/v1/admin/move/paired-machines']['get']['responses'][200]
>[number];

const BASE = '/api/v1/admin/move';

export const fetchMove = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<MoveView>('GET', BASE, { signal });

export const fetchChecks = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<MoveChecks>('GET', '/api/v1/admin/move/checks', { signal });

export const fetchLinks = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<MoveLinks>('GET', '/api/v1/admin/move/links', { signal });

export async function connectTarget(
  api: PlatformApi,
  body: MoveConnectBody,
  idempotencyKey: string,
): Promise<MoveView> {
  return unwrap(
    await api.request<MoveView>('POST', '/api/v1/admin/move/target:connect', {
      body,
      idempotencyKey,
    }),
  );
}

export const fetchTargets = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<MoveTargetOptions>('GET', '/api/v1/admin/move/targets', { signal });

export const fetchDigitalOceanChoices = (
  api: PlatformApi,
  connection: string,
  signal?: AbortSignal,
) =>
  api.request<MoveDigitalOceanChoices>('GET', '/api/v1/admin/move/servers/digitalocean/choices', {
    query: { connection },
    signal,
  });

export const fetchPairedMachines = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<MovePairedMachine[]>('GET', '/api/v1/admin/move/paired-machines', { signal });

export const fetchServer = (api: PlatformApi, id: string, signal?: AbortSignal) =>
  api.request<MoveServer>('GET', '/api/v1/admin/move/servers/{id}', {
    pathParams: { id },
    signal,
  });

export const fetchReconnect = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<MoveReconnect>('GET', '/api/v1/admin/move/reconnect', { signal });

export async function createServer(
  api: PlatformApi,
  body: MoveCreateServer,
  idempotencyKey: string,
): Promise<MoveServerCreated> {
  return unwrap(
    await api.request<MoveServerCreated>('POST', '/api/v1/admin/move/servers', {
      body,
      idempotencyKey,
    }),
  );
}

/**
 * `:connect` of an own server on the home network (ADR-0125 R1): the fingerprint the server
 * printed where it was installed. The answer is the server, connected; a server with another
 * fingerprint is `409 fingerprint_mismatch`, and nothing is sent to it.
 */
export async function connectServer(
  api: PlatformApi,
  id: string,
  fingerprint: string,
  idempotencyKey: string,
): Promise<MoveServer> {
  return unwrap(
    await api.request<MoveServer>('POST', '/api/v1/admin/move/servers/{id}:connect', {
      pathParams: { id },
      body: { fingerprint },
      idempotencyKey,
    }),
  );
}

/** `:destroy` and `:release` of one server; the answer is the server. */
export async function serverAction(
  api: PlatformApi,
  id: string,
  action: 'destroy' | 'release',
  idempotencyKey: string,
): Promise<MoveServer> {
  return unwrap(
    await api.request<MoveServer>(
      'POST',
      action === 'destroy'
        ? '/api/v1/admin/move/servers/{id}:destroy'
        : '/api/v1/admin/move/servers/{id}:release',
      { pathParams: { id }, idempotencyKey },
    ),
  );
}

/** The way back: the computer's code; the wait for it starts. */
export async function awaitComputer(
  api: PlatformApi,
  code: string,
  idempotencyKey: string,
): Promise<MoveAwaiting> {
  return unwrap(
    await api.request<MoveAwaiting>('POST', '/api/v1/admin/move/target:await', {
      body: { code },
      idempotencyKey,
    }),
  );
}

export async function reconnectDone(
  api: PlatformApi,
  item: string,
  idempotencyKey: string,
): Promise<MoveReconnectItem> {
  return unwrap(
    await api.request<MoveReconnectItem>('POST', '/api/v1/admin/move/reconnect/{item}:done', {
      pathParams: { item },
      idempotencyKey,
    }),
  );
}

export async function reconnectTest(
  api: PlatformApi,
  item: string,
  idempotencyKey: string,
): Promise<{ authorize_url: string }> {
  return unwrap(
    await api.request<{ authorize_url: string }>(
      'POST',
      '/api/v1/admin/move/reconnect/{item}:test',
      { pathParams: { item }, idempotencyKey },
    ),
  );
}

/** The file the Helm line reads, as a blob to save (`text/plain`, which the JSON client does not read). */
export async function fetchSetupFile(id: string): Promise<Blob> {
  const response = await fetch(
    new URL(
      `/api/v1/admin/move/servers/${encodeURIComponent(id)}/setup-file`,
      window.location.href,
    ),
    { credentials: 'same-origin', headers: { Accept: 'text/plain' } },
  );
  if (!response.ok) throw new Error('The setup file could not be read.');
  return response.blob();
}

/** A write with no body whose answer is the new `MoveView`. */
export type MoveAction =
  | '/api/v1/admin/move/target:release'
  | '/api/v1/admin/move:start'
  | '/api/v1/admin/move:retry'
  | '/api/v1/admin/move:cancel';

export async function moveAction(
  api: PlatformApi,
  path: MoveAction,
  idempotencyKey: string,
): Promise<MoveView> {
  return unwrap(await api.request<MoveView>('POST', path, { idempotencyKey }));
}

export async function testProvider(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<MoveProviderTest> {
  return unwrap(
    await api.request<MoveProviderTest>('POST', '/api/v1/admin/move/providers/{id}:test', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

export async function decideThread(
  api: PlatformApi,
  key: string,
  decision: MoveDecision,
  idempotencyKey: string,
): Promise<unknown> {
  return unwrap(
    await api.request('POST', '/api/v1/admin/move/threads/{key}:decide', {
      pathParams: { key },
      body: { decision },
      idempotencyKey,
    }),
  );
}

export async function deactivatePerson(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<unknown> {
  return unwrap(
    await api.request('POST', '/api/v1/admin/move/people/{id}:deactivate', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

export async function refreshLinks(api: PlatformApi, idempotencyKey: string): Promise<MoveLinks> {
  return unwrap(
    await api.request<MoveLinks>('POST', '/api/v1/admin/move/links:refresh', { idempotencyKey }),
  );
}

export async function switchOver(
  api: PlatformApi,
  keepFallback: boolean,
  idempotencyKey: string,
): Promise<MoveView> {
  return unwrap(
    await api.request<MoveView>('POST', '/api/v1/admin/move:switch', {
      body: { keep_fallback: keepFallback },
      idempotencyKey,
    }),
  );
}

/** The states in which a step is running: the page polls while the attempt is in one. */
export const RUNNING_STATES: readonly MoveAttemptState[] = [
  'freezing',
  'exporting',
  'uploading',
  'restoring',
];

export const isRunning = (view: MoveView | undefined): boolean =>
  view?.attempt != null && RUNNING_STATES.includes(view.attempt.state);

/** The way back: the page keeps reading the move while the computer has not dialed yet. */
export const isAwaiting = (view: MoveView | undefined): boolean =>
  view?.awaiting != null &&
  (view.awaiting.state === 'waiting' || view.awaiting.state === 'connecting');

/** The states of a server on its way up or down: the page reads it again while it is in one. */
export const SERVER_BUSY_STATES: readonly string[] = [
  'requested',
  'creating',
  'installing',
  'waiting_dns',
  'waiting_tls',
  'answering',
  'destroying',
];
