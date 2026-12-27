import { ApiError, unwrap } from '@wrapt/api-client/query';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { handlers } from '@/mocks/handlers';
import { endMockSession, mockState, resetMockState } from '@/mocks/state';
import { mockThreads, resetMockThreads } from '@/mocks/threads';
import { signInMock } from '@/shell/states/test-harness';
import { fetchSetupSteps } from './api';
import {
  AiAccountError,
  checkBucket,
  connectAiAccount,
  createHeldBucket,
  disableLocalRunner,
  enableLocalRunner,
  fetchEnvironment,
  fetchLocalRunner,
  fetchPoolBuckets,
  inviteTeam,
  setBucketCredential,
  CREDENTIAL_TYPE,
} from './panel-api';

const server = setupServer(...handlers);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});

let signed: ReturnType<typeof signInMock>;
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  resetMockThreads();
  signed = signInMock();
});
afterEach(() => {
  endMockSession();
  server.resetHandlers();
});

const key = () => `test-${Math.random().toString(36).slice(2)}`;
const SECRET = 'sk-ant-oat01-example-token';

describe('panel-api: the environment check', () => {
  it('reads the environment of the machine', async () => {
    const env = unwrap(await fetchEnvironment(signed.api));
    expect(env).toMatchObject({ os: 'macos', origin_loopback: true, members: 1 });
    expect(env.tools.git).toMatchObject({ found: true });
  });

  it('follows the scenario', async () => {
    mockState.setup.environment = 'container';
    const env = unwrap(await fetchEnvironment(signed.api));
    expect(env.in_container).toBe(true);
    expect(env.tools.docker.found).toBe(false);
  });

  it('is 404 for a member', async () => {
    const member = signInMock(1);
    const result = await fetchEnvironment(member.api);
    expect(result.response.status).toBe(404);
    expect(() => unwrap(result)).toThrow(ApiError);
  });
});

describe('panel-api: the local runner', () => {
  it('reads the status, enables with the acknowledgement and disables', async () => {
    const off = unwrap(await fetchLocalRunner(signed.api));
    expect(off).toMatchObject({ available: true, enabled: false, state: 'off' });
    const starting = await enableLocalRunner(signed.api, key());
    expect(starting).toMatchObject({ enabled: true, state: 'starting', profile: 'managed-local' });
    expect(unwrap(await fetchLocalRunner(signed.api)).state).toBe('starting');
    expect(unwrap(await fetchLocalRunner(signed.api)).state).toBe('running');
    const stopping = await disableLocalRunner(signed.api, key());
    expect(stopping).toMatchObject({ enabled: false, state: 'stopping' });
  });

  it('sends the acknowledgement in the enable body', async () => {
    let body: unknown;
    server.use(
      http.post('http://localhost:3000/api/v1/admin/local-runner\\:enable', async ({ request }) => {
        body = await request.json();
        return HttpResponse.json({
          available: true,
          reasons: [],
          enabled: true,
          state: 'starting',
          profile: 'managed-local',
        });
      }),
    );
    await enableLocalRunner(signed.api, key());
    expect(body).toEqual({ acknowledge: true });
  });

  it('answers 404 without OV2, which the caller reads as "coming"', async () => {
    mockState.setup.localRunnerApi = 'absent';
    const result = await fetchLocalRunner(signed.api);
    expect(result.response.status).toBe(404);
  });

  it('refuses where it is not available, with the 409 conflict', async () => {
    mockState.setup.environment = 'server';
    await expect(enableLocalRunner(signed.api, key())).rejects.toMatchObject({ status: 409 });
    expect(unwrap(await fetchLocalRunner(signed.api)).reasons).toContainEqual({
      code: 'more_than_one_person',
      message: 'More than one person uses this instance.',
    });
  });

  it('needs a recent sign-in', async () => {
    mockState.stepUpRequired = true;
    await expect(enableLocalRunner(signed.api, key())).rejects.toMatchObject({
      code: 'step_up_required',
    });
  });
});

describe('panel-api: the seat pool flow', () => {
  const holderId = () => signed.userId;

  it('names the credential type of every provider, API keys for OpenCode included (OS5c-1)', () => {
    expect(CREDENTIAL_TYPE).toEqual({
      anthropic: 'claude_oauth_token',
      openai: 'codex_auth_json',
      anthropic_api: 'anthropic_api_key',
      openai_api: 'openai_api_key',
    });
  });

  it('connects an Anthropic API key for OpenCode', async () => {
    const made = await connectAiAccount(signed.api, {
      provider: 'anthropic_api',
      holderId: holderId(),
      credential: { type: CREDENTIAL_TYPE.anthropic_api, secret: 'sk-ant-api03-example-key-0001' },
    });
    expect(made).toMatchObject({
      provider: 'anthropic_api',
      plan: 'API key',
      account_email: null,
      credential: { credential_type: 'anthropic_api_key' },
    });
  });

  it('creates a personal bucket, sets the credential and checks it', async () => {
    const made = await createHeldBucket(
      signed.api,
      { provider: 'anthropic', holderId: holderId(), sharing: 'personal' },
      key(),
    );
    expect(made).toMatchObject({
      provider: 'anthropic',
      sharing: 'personal',
      holder_id: holderId(),
      credential: null,
    });
    const set = await setBucketCredential(
      signed.api,
      made.id,
      { type: CREDENTIAL_TYPE.anthropic, secret: SECRET },
      key(),
    );
    expect(set.credential).toMatchObject({ credential_type: 'claude_oauth_token' });
    expect(JSON.stringify(set)).not.toContain(SECRET);
    const checked = await checkBucket(signed.api, made.id, key());
    expect(checked.last_checked_at).not.toBeNull();
  });

  it('connectAiAccount does the three calls and the account counts for the ai step', async () => {
    mockState.setup.aiScenario = 'none';
    const steps = async () => unwrap(await fetchSetupSteps(signed.api)).items;
    expect((await steps()).find((s) => s.id === 'ai')?.state).toBe('todo');
    const bucket = await connectAiAccount(signed.api, {
      provider: 'openai',
      holderId: holderId(),
      credential: { type: CREDENTIAL_TYPE.openai, secret: '{"auth_mode":"chatgpt"}' },
    });
    expect(bucket).toMatchObject({
      provider: 'openai',
      credential: { credential_type: 'codex_auth_json' },
    });
    expect((await steps()).find((s) => s.id === 'ai')?.state).toBe('done');
    const list = unwrap(await fetchPoolBuckets(signed.api));
    expect(list.map((b) => b.id)).toEqual([bucket.id]);
  });

  it('a failure after the bucket exists names the bucket, and a retry reuses it', async () => {
    mockState.setup.aiScenario = 'none';
    await fetchSetupSteps(signed.api);
    const failure = await connectAiAccount(signed.api, {
      provider: 'anthropic',
      holderId: holderId(),
      // The wrong kind for the provider: the credential call is refused.
      credential: { type: CREDENTIAL_TYPE.openai, secret: 'x' },
    }).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(AiAccountError);
    const { bucketId } = failure as AiAccountError;
    const retry = await connectAiAccount(signed.api, {
      provider: 'anthropic',
      holderId: holderId(),
      credential: { type: CREDENTIAL_TYPE.anthropic, secret: SECRET },
      bucketId,
    });
    expect(retry.id).toBe(bucketId);
    expect(unwrap(await fetchPoolBuckets(signed.api))).toHaveLength(1);
  });

  it('refuses a credential that says it is invalid and keeps the bucket', async () => {
    mockState.setup.aiScenario = 'none';
    await fetchSetupSteps(signed.api);
    const failure = await connectAiAccount(signed.api, {
      provider: 'openai',
      holderId: holderId(),
      credential: { type: CREDENTIAL_TYPE.openai, secret: 'an invalid auth file' },
    }).catch((error: unknown) => error);
    expect(failure).toBeInstanceOf(AiAccountError);
    expect((failure as AiAccountError).message).toBe('This does not look like a Codex auth file.');
    expect(unwrap(await fetchPoolBuckets(signed.api))).toMatchObject([{ credential: null }]);
    const claude = await connectAiAccount(signed.api, {
      provider: 'anthropic',
      holderId: holderId(),
      credential: { type: CREDENTIAL_TYPE.anthropic, secret: 'INVALID' },
    }).catch((error: unknown) => error);
    expect((claude as AiAccountError).message).toBe('This does not look like a Claude token.');
  });

  it('says the seat store is missing with 503 and writes nothing', async () => {
    mockThreads.seatStoreConfigured = false;
    const made = await createHeldBucket(
      signed.api,
      { provider: 'anthropic', holderId: holderId(), sharing: 'personal' },
      key(),
    );
    await expect(
      setBucketCredential(
        signed.api,
        made.id,
        { type: CREDENTIAL_TYPE.anthropic, secret: SECRET },
        key(),
      ),
    ).rejects.toMatchObject({ status: 503 });
  });
});

describe('panel-api: invites', () => {
  it('invites people and returns the links once', async () => {
    const answer = await inviteTeam(
      signed.api,
      { emails: ['new.person@wrapt.example'], role: 'member', send_email: false },
      key(),
    );
    expect(answer.results).toHaveLength(1);
    expect(answer.results[0]).toMatchObject({
      email: 'new.person@wrapt.example',
      outcome: 'invited',
    });
    expect(answer.results[0]?.link).toContain('/invite#');
  });
});
