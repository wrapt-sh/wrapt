import type { Paths } from '@wrapt/api-client/client';
import { newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi, PlatformPath } from '@/data/api';
import type { LocalRunnerEnableBody, LocalRunnerStatus } from './local-runner-types';

type Json<T> = T extends { content: { 'application/json': infer B } } ? B : never;

/** `GET /api/v1/admin/auth-providers`: every sign-in provider, in sign-in page order. */
export type ProviderList = Json<Paths['/api/v1/admin/auth-providers']['get']['responses'][200]>;
export type ProviderView = ProviderList['items'][number];
/** `GET /api/v1/admin/signup`: the sign-up policy. */
export type SignupPolicy = Json<Paths['/api/v1/admin/signup']['get']['responses'][200]>;
export type SignupMode = SignupPolicy['mode'];
export type SignupPatch = Json<Paths['/api/v1/admin/signup']['patch']['requestBody']>;
/** `POST /api/v1/admin/instance/presets/{id}:apply`: what happened to each plugin. */
export type PresetApplied = Json<
  Paths['/api/v1/admin/instance/presets/{id}:apply']['post']['responses'][200]
>;
/** `GET /api/v1/admin/demo`: the sample data of every module. */
export type DemoStatus = Json<Paths['/api/v1/admin/demo']['get']['responses'][200]>;
/** `POST /api/v1/admin/demo:apply` and `:remove`: what each module did. */
export type DemoReport = Json<Paths['/api/v1/admin/demo:apply']['post']['responses'][200]>;

/** `GET /api/v1/admin/instance/environment`: what this machine and instance can do (OV1 A3). */
export type EnvironmentView = Json<
  Paths['/api/v1/admin/instance/environment']['get']['responses'][200]
>;
export type RunnerSummary = EnvironmentView['runners'][number];
/** OV2's state as the environment check reports it (`null` while OV2 is absent). */
export type LocalRunnerView = NonNullable<EnvironmentView['local_runner']>;

/** `GET /api/v1/threads/pool/buckets`: the AI accounts; never a secret. Admins only. */
export type PoolBucket = Json<Paths['/api/v1/threads/pool/buckets']['post']['responses'][201]>;
export type CreateBucketBody = Json<Paths['/api/v1/threads/pool/buckets']['post']['requestBody']>;
export type SetCredentialBody = Json<
  Paths['/api/v1/threads/pool/buckets/{id}/credential']['post']['requestBody']
>;
export type BucketProvider = CreateBucketBody['provider'];
export type CredentialType = SetCredentialBody['credential_type'];
/**
 * `GET /api/v1/threads/repos/available` (OV4h): one page of the repositories an admin may bind,
 * from the GitHub connection (`source: 'github'`) or the server's allow-list (`'allow_list'`).
 */
export type RepoPage = Json<Paths['/api/v1/threads/repos/available']['get']['responses'][200]>;
export type RepoCandidate = RepoPage['items'][number];
/** The page size the repository lists ask for. */
export const REPO_PAGE_SIZE = 50;
/** `POST /api/v1/admin/invites`: one result per address; the links are in this answer only. */
export type InviteBody = Json<Paths['/api/v1/admin/invites']['post']['requestBody']>;
export type InviteAnswer = Json<Paths['/api/v1/admin/invites']['post']['responses'][200]>;
export type InviteResult = InviteAnswer['results'][number];

/** The `If-Match` of a row revision: the ETag the server sends is the quoted number. */
const ifMatch = (revision: number): string => `"${String(revision)}"`;

export const fetchProviders = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<ProviderList>('GET', '/api/v1/admin/auth-providers', { signal });

/** Turns a provider on or off, with the revision it was read at (`If-Match`). */
export async function setProviderEnabled(
  api: PlatformApi,
  provider: Pick<ProviderView, 'id' | 'revision'>,
  enabled: boolean,
  idempotencyKey: string,
): Promise<ProviderView> {
  const path = enabled
    ? '/api/v1/admin/auth-providers/{id}:enable'
    : '/api/v1/admin/auth-providers/{id}:disable';
  return unwrap(
    await api.request<ProviderView>('POST', path, {
      pathParams: { id: provider.id },
      ifMatch: ifMatch(provider.revision),
      idempotencyKey,
    }),
  );
}

export const fetchSignup = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<SignupPolicy>('GET', '/api/v1/admin/signup', { signal });

/**
 * Changes the sign-up policy with the revision it was read at. `409` with the reason
 * `verification_unavailable` when `domain` or `approval` has no way to verify an address.
 */
export async function patchSignup(
  api: PlatformApi,
  policy: Pick<SignupPolicy, 'revision'>,
  body: SignupPatch,
  idempotencyKey: string,
): Promise<SignupPolicy> {
  return unwrap(
    await api.request<SignupPolicy>('PATCH', '/api/v1/admin/signup', {
      body,
      ifMatch: ifMatch(policy.revision),
      idempotencyKey,
    }),
  );
}

export async function applyPreset(
  api: PlatformApi,
  id: string,
  idempotencyKey: string,
): Promise<PresetApplied> {
  return unwrap(
    await api.request<PresetApplied>('POST', '/api/v1/admin/instance/presets/{id}:apply', {
      pathParams: { id },
      idempotencyKey,
    }),
  );
}

/** `GET /api/v1/admin/instance/presets`: the presets and the sign-up mode each one intends. */
export type PresetList = Json<Paths['/api/v1/admin/instance/presets']['get']['responses'][200]>;

export const fetchPresets = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<PresetList>('GET', '/api/v1/admin/instance/presets', { signal });

export const fetchDemo = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<DemoStatus>('GET', '/api/v1/admin/demo', { signal });

export async function changeDemo(
  api: PlatformApi,
  action: 'apply' | 'remove',
  idempotencyKey: string,
): Promise<DemoReport> {
  const path = action === 'apply' ? '/api/v1/admin/demo:apply' : '/api/v1/admin/demo:remove';
  return unwrap(await api.request<DemoReport>('POST', path, { idempotencyKey }));
}

export const fetchEnvironment = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<EnvironmentView>('GET', '/api/v1/admin/instance/environment', { signal });

/**
 * The managed local runner (OV2). Its paths are not in the generated schema until OV2 lands, so
 * the path is cast: the request is the same.
 */
const LOCAL_RUNNER = '/api/v1/admin/local-runner' as unknown as PlatformPath;
const LOCAL_RUNNER_ENABLE = '/api/v1/admin/local-runner:enable' as unknown as PlatformPath;
const LOCAL_RUNNER_DISABLE = '/api/v1/admin/local-runner:disable' as unknown as PlatformPath;

/** The raw result: a server without OV2 answers 404 (feature detection is the caller's). */
export const fetchLocalRunner = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<LocalRunnerStatus>('GET', LOCAL_RUNNER, { signal });

/**
 * `POST /admin/local-runner:enable` with the person's acknowledgement. `step_up_required` needs a
 * recent sign-in; `409` carries the stable reason (`more_than_one_person`, `not_local_instance`...).
 */
export async function enableLocalRunner(
  api: PlatformApi,
  idempotencyKey: string,
): Promise<LocalRunnerStatus> {
  const body: LocalRunnerEnableBody = { acknowledge: true };
  return unwrap(
    await api.request<LocalRunnerStatus>('POST', LOCAL_RUNNER_ENABLE, { body, idempotencyKey }),
  );
}

export async function disableLocalRunner(
  api: PlatformApi,
  idempotencyKey: string,
): Promise<LocalRunnerStatus> {
  return unwrap(
    await api.request<LocalRunnerStatus>('POST', LOCAL_RUNNER_DISABLE, { idempotencyKey }),
  );
}

export const fetchPoolBuckets = (api: PlatformApi, signal?: AbortSignal) =>
  api.request<PoolBucket[]>('GET', '/api/v1/threads/pool/buckets', { signal });

/**
 * A seat bucket held by one person, with the provider's default slots: their own account
 * (`personal`), or a seat the organisation owns (`org_seat`).
 */
export async function createHeldBucket(
  api: PlatformApi,
  input: { provider: BucketProvider; holderId: string; sharing: 'personal' | 'org_seat' },
  idempotencyKey: string,
): Promise<PoolBucket> {
  const body: CreateBucketBody = {
    provider: input.provider,
    sharing: input.sharing,
    holder_id: input.holderId,
  };
  return unwrap(
    await api.request<PoolBucket>('POST', '/api/v1/threads/pool/buckets', {
      body,
      idempotencyKey,
    }),
  );
}

/** Adds the credential of a bucket. Write-only: the secret is never returned. */
export async function setBucketCredential(
  api: PlatformApi,
  bucketId: string,
  credential: { type: CredentialType; secret: string },
  idempotencyKey: string,
): Promise<PoolBucket> {
  const body: SetCredentialBody = { credential_type: credential.type, secret: credential.secret };
  return unwrap(
    await api.request<PoolBucket>('POST', '/api/v1/threads/pool/buckets/{id}/credential', {
      pathParams: { id: bucketId },
      body,
      idempotencyKey,
    }),
  );
}

/** Runs the health probe of a bucket now. */
export async function checkBucket(
  api: PlatformApi,
  bucketId: string,
  idempotencyKey: string,
): Promise<PoolBucket> {
  return unwrap(
    await api.request<PoolBucket>('POST', '/api/v1/threads/pool/buckets/{id}:check', {
      pathParams: { id: bucketId },
      idempotencyKey,
    }),
  );
}

/** What `connectAiAccount` takes: the provider, who holds the account and its credential. */
export interface AiAccountInput {
  provider: BucketProvider;
  holderId: string;
  /** Whose account it is (default: the holder's own). */
  sharing?: 'personal' | 'org_seat' | undefined;
  credential: { type: CredentialType; secret: string };
  /** A bucket made by an earlier try that stopped at the credential: reused, not duplicated. */
  bucketId?: string | undefined;
}

/** The credential kind of each provider: the API keys are OpenCode's (ADR-0118 OS5c-1). */
export const CREDENTIAL_TYPE: Record<BucketProvider, CredentialType> = {
  anthropic: 'claude_oauth_token',
  openai: 'codex_auth_json',
  anthropic_api: 'anthropic_api_key',
  openai_api: 'openai_api_key',
};

/**
 * The AI accounts panel's flow (OV1 item 5): create a bucket held by the signed-in admin,
 * set its credential, then check it. A failure of a later call leaves the bucket: the error
 * carries it as `bucketId`, so a retry with that id does not create a second one.
 */
export async function connectAiAccount(
  api: PlatformApi,
  input: AiAccountInput,
): Promise<PoolBucket> {
  let bucketId = input.bucketId;
  if (bucketId === undefined) {
    const made = await createHeldBucket(
      api,
      {
        provider: input.provider,
        holderId: input.holderId,
        sharing: input.sharing ?? 'personal',
      },
      newIdempotencyKey(),
    );
    bucketId = made.id;
  }
  try {
    await setBucketCredential(api, bucketId, input.credential, newIdempotencyKey());
    return await checkBucket(api, bucketId, newIdempotencyKey());
  } catch (error) {
    throw new AiAccountError(bucketId, error);
  }
}

/** A failure after the bucket exists: `cause` is the API error, `bucketId` lets a retry resume. */
export class AiAccountError extends Error {
  readonly bucketId: string;
  constructor(bucketId: string, cause: unknown) {
    super(cause instanceof Error ? cause.message : 'The account could not be connected', {
      cause,
    });
    this.name = 'AiAccountError';
    this.bucketId = bucketId;
  }
}

/**
 * One page of the repositories an admin may bind (`GET /threads/repos/available`), narrowed by the
 * search text `q` and, with `project`, marked `bound`. `cursor` is the `next_cursor` of the page before.
 */
export const fetchRepoPage = (
  api: PlatformApi,
  project: string | undefined,
  q: string,
  cursor: string | null,
  signal?: AbortSignal,
) =>
  api.request<RepoPage>('GET', '/api/v1/threads/repos/available', {
    query: {
      project,
      q: q === '' ? undefined : q,
      limit: REPO_PAGE_SIZE,
      cursor: cursor ?? undefined,
    },
    signal,
  });

/** Invites people by email (admin). The answer holds the links, shown once: never cache it. */
export async function inviteTeam(
  api: PlatformApi,
  body: InviteBody,
  idempotencyKey: string,
): Promise<InviteAnswer> {
  return unwrap(
    await api.request<InviteAnswer>('POST', '/api/v1/admin/invites', { body, idempotencyKey }),
  );
}
