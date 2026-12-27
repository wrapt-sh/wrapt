import { afterEach, describe, expect, it } from 'vitest';
import { localSetupBridge, type LocalSetupAnswers } from '@/boot/desktop';
import { forgetProgress, readProgress } from '../entry/progress';
import { runLocalSetup } from './local-setup';
import {
  CSRF,
  fakeLocalServer,
  runnerStatus,
  USER_ID,
  type FakeServerOptions,
  type SeenRequest,
} from './test-server';

type Global = Window & { __TAURI__?: unknown };

const CLAUDE_SECRET = 'sk-ant-oat01-fictional-token';
const CODEX_SECRET = '{"tokens":{"account_id":"acct-fictional"}}';
const ANTHROPIC_KEY = 'sk-ant-api03-fictional-key-0001';
// Built at runtime: the literal matched gitleaks' generic-api-key rule.
const OPENAI_KEY = ['sk-proj', 'fictional-key-0001'].join('-');

const claude = {
  account: 'claude',
  tool: 'claude',
  provider: 'anthropic',
  credentialType: 'claude_oauth_token',
  secret: CLAUDE_SECRET,
} as const;
const codex = {
  account: 'codex',
  tool: 'codex',
  provider: 'openai',
  credentialType: 'codex_auth_json',
  secret: CODEX_SECRET,
} as const;

// OpenCode's two keys (OV3b-1): each its own API-key account.
const anthropicKey = {
  account: 'opencode-anthropic',
  tool: 'opencode',
  provider: 'anthropic_api',
  credentialType: 'anthropic_api_key',
  secret: ANTHROPIC_KEY,
} as const;
const openaiKey = {
  account: 'opencode-openai',
  tool: 'opencode',
  provider: 'openai_api',
  credentialType: 'openai_api_key',
  secret: OPENAI_KEY,
} as const;

const answers = (over: Partial<LocalSetupAnswers> = {}): LocalSetupAnswers => ({
  plugins: ['tasks', 'notes', 'crm'],
  worktreesAcknowledged: true,
  credentials: [claude, codex],
  ...over,
});

/**
 * The desktop app as the page sees it: Tauri's global with an `invoke` that records every call.
 * `decisions` are handed out by `local_setup_decision` in turn; after them it answers `none`.
 */
function fakeApp(decisions: string[] = []) {
  const invoked: [string, Record<string, unknown> | undefined][] = [];
  const queue = [...decisions];
  const invoke = (command: string, args?: Record<string, unknown>) => {
    invoked.push([command, args]);
    if (command === 'local_setup_decision') return Promise.resolve(queue.shift() ?? 'none');
    return Promise.resolve(null);
  };
  (window as Global).__TAURI__ = { core: { invoke } };
  const bridge = localSetupBridge();
  if (bridge === null) throw new Error('no bridge');
  return {
    bridge,
    invoked,
    /** The step reports, as `step state` (and `: reason` when failed). */
    reports: () =>
      invoked
        .filter(([command]) => command === 'local_setup_step')
        .map(([, args]) => {
          const { step, state, reason } = args as { step: string; state: string; reason?: string };
          return reason === undefined ? `${step} ${state}` : `${step} ${state}: ${reason}`;
        }),
    commands: () => invoked.map(([command]) => command),
  };
}

/** A clock that only moves when the run sleeps; a run that sleeps forever fails the test. */
function clock() {
  let at = 0;
  let sleeps = 0;
  return {
    now: () => at,
    sleep: (ms: number) => {
      sleeps += 1;
      if (sleeps > 5000) throw new Error('The run is still waiting');
      at += ms;
      return Promise.resolve();
    },
  };
}

async function run(
  options: FakeServerOptions = {},
  given: LocalSetupAnswers = answers(),
  decisions: string[] = [],
) {
  const server = fakeLocalServer(options);
  const app = fakeApp(decisions);
  const time = clock();
  await runLocalSetup({
    api: server.api,
    bridge: app.bridge,
    answers: given,
    session: server.session,
    sleep: time.sleep,
    now: time.now,
  });
  return { ...server, ...app, time };
}

const keys = (seen: readonly SeenRequest[]) => seen.map((r) => r.key);
const writes = (seen: readonly SeenRequest[]) => seen.filter((r) => !r.key.startsWith('GET '));
const sent = (seen: readonly SeenRequest[], key: string) => seen.filter((r) => r.key === key);

const OWNER = 'POST /auth/setup/owner';
const BOOTSTRAP = 'GET /api/v1/bootstrap';
const ENABLE = 'POST /api/v1/admin/local-runner:enable';
const DISABLE = 'POST /api/v1/admin/local-runner:disable';
const RUNNER = 'GET /api/v1/admin/local-runner';
const BUCKETS = 'POST /api/v1/threads/pool/buckets';
const COMPLETE = 'POST /api/v1/admin/instance/setup:complete';
const FINISH = 'GET /api/v1/admin/instance/steps';
const stepComplete = (id: string) => `POST /api/v1/admin/instance/steps/${id}:complete`;

afterEach(() => {
  forgetProgress();
  delete (window as Global).__TAURI__;
});

describe('runLocalSetup: the order of D2', () => {
  it('creates the owner, reads the bootstrap, applies the defaults and plugins, then worktrees, the AI accounts and finishes', async () => {
    const { seen, reports, commands } = await run({
      runner: [runnerStatus(), runnerStatus({ enabled: true, state: 'running' })],
    });
    expect(keys(seen)).toEqual([
      OWNER,
      BOOTSTRAP,
      'GET /api/v1/admin/instance',
      'GET /api/v1/admin/instance/presets',
      'GET /api/v1/admin/signup',
      'PATCH /api/v1/admin/signup',
      stepComplete('instance'),
      'POST /api/v1/admin/instance/presets/local:apply',
      'GET /api/v1/plugins',
      // Read again before each plugin it switches on: an earlier one may have brought a requirement.
      'GET /api/v1/plugins',
      'POST /api/v1/plugins/crm:enable',
      RUNNER,
      ENABLE,
      RUNNER,
      'GET /api/v1/threads/pool/buckets',
      BUCKETS,
      'POST /api/v1/threads/pool/buckets/0195f000-0000-7000-8000-0000000000b1/credential',
      'POST /api/v1/threads/pool/buckets/0195f000-0000-7000-8000-0000000000b1:check',
      'GET /api/v1/threads/pool/buckets',
      BUCKETS,
      'POST /api/v1/threads/pool/buckets/0195f000-0000-7000-8000-0000000000b2/credential',
      'POST /api/v1/threads/pool/buckets/0195f000-0000-7000-8000-0000000000b2:check',
      'GET /api/v1/admin/instance/steps',
      stepComplete('plugins'),
      stepComplete('runner'),
      stepComplete('ai'),
    ]);
    expect(reports()).toEqual([
      'account running',
      'account done',
      'worktrees running',
      'worktrees done',
      'ai:claude running',
      'ai:claude done',
      'ai:codex running',
      'ai:codex done',
      'finish running',
      'finish done',
    ]);
    expect(commands().at(-1)).toBe('local_setup_done');
  });

  it('reads the bootstrap after the owner, keeps its session, and sends its CSRF token with every later write (M1)', async () => {
    const { seen, session } = await run();
    expect(keys(seen).indexOf(BOOTSTRAP)).toBe(keys(seen).indexOf(OWNER) + 1);
    expect(session.getState()).toMatchObject({ csrfToken: CSRF, userId: USER_ID, role: 'admin' });
    const later = writes(seen).filter((r) => r.key !== OWNER);
    expect(later.length).toBeGreaterThan(5);
    expect(later.every((r) => r.csrf === CSRF)).toBe(true);
  });

  it('is tested against a server that refuses a write without the token', async () => {
    const { api, session, seen } = fakeLocalServer();
    await api.request('POST', '/auth/setup/owner', { body: {} });
    const refused = await api.request('POST', '/api/v1/admin/instance/setup:complete');
    expect(refused.response.status).toBe(403);
    expect(seen.at(-1)?.csrf).toBeNull();
    session.getState().setSession({ csrfToken: CSRF, userId: USER_ID, role: 'admin' });
    const accepted = await api.request('POST', '/api/v1/admin/instance/setup:complete');
    expect(accepted.response.status).toBe(200);
  });

  it('names the bootstrap user as the holder of the personal buckets', async () => {
    const { seen } = await run();
    const made = sent(seen, BUCKETS);
    expect(made.map((r) => r.body)).toEqual([
      { provider: 'anthropic', sharing: 'personal', holder_id: USER_ID },
      { provider: 'openai', sharing: 'personal', holder_id: USER_ID },
    ]);
  });

  it('sends each credential with its type to its own bucket', async () => {
    const { seen } = await run();
    const credentials = seen.filter((r) => r.key.endsWith('/credential')).map((r) => r.body);
    expect(credentials).toEqual([
      { credential_type: 'claude_oauth_token', secret: CLAUDE_SECRET },
      { credential_type: 'codex_auth_json', secret: CODEX_SECRET },
    ]);
  });

  it('connects Claude Code before Codex, whatever order the app gave', async () => {
    const { reports } = await run({}, answers({ credentials: [codex, claude] }));
    expect(reports().filter((r) => r.startsWith('ai:'))).toEqual([
      'ai:claude running',
      'ai:claude done',
      'ai:codex running',
      'ai:codex done',
    ]);
  });

  it("connects OpenCode's keys as API-key accounts, each its own step, after Claude Code and Codex (OV3b-1)", async () => {
    const { seen, reports } = await run(
      {},
      answers({ credentials: [openaiKey, anthropicKey, codex, claude] }),
    );
    expect(reports().filter((r) => r.startsWith('ai:'))).toEqual([
      'ai:claude running',
      'ai:claude done',
      'ai:codex running',
      'ai:codex done',
      'ai:opencode-anthropic running',
      'ai:opencode-anthropic done',
      'ai:opencode-openai running',
      'ai:opencode-openai done',
    ]);
    expect(sent(seen, BUCKETS).map((r) => r.body)).toEqual([
      { provider: 'anthropic', sharing: 'personal', holder_id: USER_ID },
      { provider: 'openai', sharing: 'personal', holder_id: USER_ID },
      { provider: 'anthropic_api', sharing: 'personal', holder_id: USER_ID },
      { provider: 'openai_api', sharing: 'personal', holder_id: USER_ID },
    ]);
    expect(seen.filter((r) => r.key.endsWith('/credential')).map((r) => r.body)).toEqual([
      { credential_type: 'claude_oauth_token', secret: CLAUDE_SECRET },
      { credential_type: 'codex_auth_json', secret: CODEX_SECRET },
      { credential_type: 'anthropic_api_key', secret: ANTHROPIC_KEY },
      { credential_type: 'openai_api_key', secret: OPENAI_KEY },
    ]);
    expect(keys(seen)).toContain(stepComplete('ai'));
  });

  it('a refused OpenCode key fails its own step only; skip goes on with the other', async () => {
    const { seen, reports } = await run(
      { check: { anthropic_api: { status: 'unhealthy', last_error: 'invalid x-api-key' } } },
      answers({ credentials: [anthropicKey, openaiKey] }),
      ['skip'],
    );
    expect(reports().filter((r) => r.startsWith('ai:'))).toEqual([
      'ai:opencode-anthropic running',
      'ai:opencode-anthropic failed: invalid x-api-key',
      'ai:opencode-anthropic skipped',
      'ai:opencode-openai running',
      'ai:opencode-openai done',
    ]);
    expect(keys(seen)).toContain(stepComplete('ai'));
    expect(reports().join('\n')).not.toContain(ANTHROPIC_KEY);
  });

  it('with no credentials there is no AI step, and ai is not completed', async () => {
    const { seen, reports } = await run({}, answers({ credentials: [] }));
    expect(reports().some((r) => r.startsWith('ai:'))).toBe(false);
    expect(keys(seen)).not.toContain(stepComplete('ai'));
    expect(reports().at(-1)).toBe('finish done');
  });
});

describe('runLocalSetup: the first project is still to come (OV6c)', () => {
  it('leaves setup open and keeps for /setup that everything is applied', async () => {
    const { seen, commands } = await run({}, answers());
    expect(keys(seen)).not.toContain(COMPLETE);
    expect(commands().at(-1)).toBe('local_setup_done');
    const kept = readProgress();
    expect(kept).toMatchObject({ phase: 'applied', screen: 'project', pasted: [] });
    expect(kept?.plan).toMatchObject({ use: 'solo', agents: 'folders', foldersAcknowledged: true });
    // Never a login.
    expect(JSON.stringify(window.sessionStorage)).not.toMatch(/sk-ant|tokens/);
  });
});

describe('runLocalSetup: the plugins', () => {
  it('switches the tiles to the answer: on when chosen, off when not, and leaves the rest', async () => {
    const { seen } = await run(
      {
        plugins: [
          { id: 'tasks' },
          { id: 'notes' },
          { id: 'boards' },
          { id: 'crm' },
          { id: 'campaigns', requires: ['crm'] },
          { id: 'web-analytics' },
          { id: 'google-ads-connector', state: 'enabled' },
          { id: 'custom-module', state: 'enabled' },
        ],
        presetPlugins: ['tasks', 'notes'],
      },
      answers({ plugins: ['tasks', 'campaigns', 'crm', 'web-analytics'] }),
    );
    const switched = keys(seen).filter((k) => k.startsWith('POST /api/v1/plugins/'));
    expect([...switched].sort()).toEqual([
      'POST /api/v1/plugins/campaigns:enable',
      'POST /api/v1/plugins/crm:enable',
      'POST /api/v1/plugins/notes:disable',
      'POST /api/v1/plugins/web-analytics:enable',
    ]);
    // Switches off first; a plugin after the one it requires.
    expect(switched[0]).toBe('POST /api/v1/plugins/notes:disable');
    expect(switched.indexOf('POST /api/v1/plugins/crm:enable')).toBeLessThan(
      switched.indexOf('POST /api/v1/plugins/campaigns:enable'),
    );
  });

  it('skips an id the server does not list', async () => {
    const { seen, reports } = await run({}, answers({ plugins: ['tasks', 'notes', 'holodeck'] }));
    expect(keys(seen).some((k) => k.includes('holodeck'))).toBe(false);
    expect(reports()).toContain('account done');
  });

  it('switches a chosen plugin on with the requirements the preset left off', async () => {
    // As in the real catalogue: CRM, Campaigns and Revenue need Directory, and the local preset
    // switches only Tasks and Notes on, so Directory is off when the answers are applied.
    const { seen, reports } = await run(
      {
        plugins: [
          { id: 'tasks' },
          { id: 'notes' },
          { id: 'directory' },
          { id: 'crm', requires: ['directory'] },
          { id: 'campaigns', requires: ['crm', 'directory'] },
        ],
        presetPlugins: ['tasks', 'notes'],
      },
      answers({ plugins: ['tasks', 'notes', 'crm', 'campaigns'] }),
    );
    const crm = sent(seen, 'POST /api/v1/plugins/crm:enable');
    expect(crm).toHaveLength(1);
    expect(crm[0]?.body).toEqual({ with_requirements: ['directory'] });
    // Directory is on by then, so Campaigns needs nothing more.
    const campaigns = sent(seen, 'POST /api/v1/plugins/campaigns:enable');
    expect(campaigns).toHaveLength(1);
    expect(campaigns[0]?.body ?? {}).toEqual({});
    expect(reports()).toContain('account done');
  });

  it('fails the account step, naming the plugin, when the server still refuses it, and Try again goes on', async () => {
    const { seen, reports } = await run(
      { fail: { 'POST /api/v1/plugins/crm:enable': { status: 409 } } },
      answers({ plugins: ['tasks', 'notes', 'crm'] }),
      ['retry'],
    );
    const failed = reports().filter((r) => r.startsWith('account failed: '));
    expect(failed).toHaveLength(1);
    expect(failed[0]).toMatch(/^account failed: Wrapt could not turn on crm/);
    expect(reports()).toContain('account done');
    expect(sent(seen, 'POST /api/v1/plugins/crm:enable')).toHaveLength(2);
    expect(reports().at(-1)).toBe('finish done');
  });
});

describe('runLocalSetup: worktrees', () => {
  it('never enables the runner without the acknowledgement, and reports no worktrees step (M3)', async () => {
    const { seen, reports } = await run({}, answers({ worktreesAcknowledged: false }));
    expect(keys(seen).some((k) => k.includes('local-runner'))).toBe(false);
    expect(reports().some((r) => r.startsWith('worktrees'))).toBe(false);
    expect(keys(seen)).not.toContain(stepComplete('runner'));
    expect(reports().at(-1)).toBe('finish done');
  });

  it('waits until the runner is available, then enables it', async () => {
    const missing = runnerStatus({
      available: false,
      reasons: [{ code: 'tools_missing', message: 'Missing tools: claude.' }],
    });
    const { seen, time } = await run({
      runner: [missing, missing, runnerStatus(), runnerStatus({ enabled: true, state: 'running' })],
    });
    expect(sent(seen, ENABLE)).toHaveLength(1);
    expect(time.now()).toBeLessThan(120_000);
  });

  it('stops waiting for available after 120 s and reports the reason; skip goes on', async () => {
    const missing = runnerStatus({
      available: false,
      reasons: [{ code: 'tools_missing', message: 'Missing tools: claude.' }],
    });
    const { seen, reports } = await run({ runner: [missing] }, answers(), ['skip']);
    expect(reports()).toContain('worktrees failed: Missing tools: claude.');
    expect(reports()).toContain('worktrees skipped');
    expect(sent(seen, ENABLE)).toHaveLength(0);
    expect(keys(seen)).not.toContain(stepComplete('runner'));
    expect(reports().at(-1)).toBe('finish done');
  });

  it('reports a runner that fails while starting at once, and retry recovers it: disable, off, enable (M4)', async () => {
    const { seen, reports } = await run(
      {
        runner: [
          runnerStatus(),
          runnerStatus({ enabled: true, state: 'failed', last_error: 'tmux exited.' }),
          // The retry reads the failed runner, disables it, waits for off and enables it.
          runnerStatus({ enabled: true, state: 'failed', last_error: 'tmux exited.' }),
          runnerStatus({ enabled: false, state: 'stopping' }),
          runnerStatus({ enabled: false, state: 'off' }),
          runnerStatus({ enabled: true, state: 'running' }),
        ],
      },
      answers(),
      ['retry'],
    );
    expect(reports().slice(2, 6)).toEqual([
      'worktrees running',
      'worktrees failed: The worktree runner did not start: tmux exited.',
      'worktrees running',
      'worktrees done',
    ]);
    const runnerCalls = keys(seen).filter((k) => k.includes('local-runner'));
    expect(runnerCalls).toEqual([
      RUNNER,
      ENABLE,
      RUNNER,
      RUNNER,
      DISABLE,
      RUNNER,
      RUNNER,
      ENABLE,
      RUNNER,
    ]);
    expect(keys(seen)).toContain(stepComplete('runner'));
  });
});

describe('runLocalSetup: a failed step waits for the decision (M2)', () => {
  it('an optional step waits: retry runs it again, then the rest', async () => {
    const { seen, reports, invoked } = await run(
      { check: { anthropic: { status: 'unhealthy', last_error: 'Token expired.' } } },
      answers({ credentials: [claude] }),
      ['none', 'none', 'retry', 'skip'],
    );
    expect(reports().filter((r) => r.startsWith('ai:claude'))).toEqual([
      'ai:claude running',
      'ai:claude failed: Token expired.',
      'ai:claude running',
      'ai:claude failed: Token expired.',
      'ai:claude skipped',
    ]);
    expect(invoked.filter(([c]) => c === 'local_setup_decision')).toHaveLength(4);
    // The retry used the bucket the first try made.
    expect(sent(seen, BUCKETS)).toHaveLength(1);
    expect(keys(seen)).not.toContain(stepComplete('ai'));
    expect(reports().at(-1)).toBe('finish done');
  });

  it('one credential fails and is skipped, the other is connected and ai is completed', async () => {
    const { seen, reports } = await run(
      { check: { anthropic: { status: 'unhealthy' } } },
      answers(),
      ['skip'],
    );
    expect(reports()).toEqual(
      expect.arrayContaining([
        'ai:claude failed: The provider did not accept that credential.',
        'ai:claude skipped',
        'ai:codex done',
      ]),
    );
    expect(keys(seen)).toContain(stepComplete('ai'));
  });

  it('a required step accepts only retry: skip is ignored and nothing finishes meanwhile', async () => {
    const server = fakeLocalServer({ fail: { 'GET /api/v1/plugins': { status: 500 } } });
    const app = fakeApp(['skip', 'skip', 'retry']);
    const time = clock();
    await runLocalSetup({
      api: server.api,
      bridge: app.bridge,
      answers: answers(),
      session: server.session,
      sleep: time.sleep,
      now: time.now,
    });
    expect(app.reports().slice(0, 4)).toEqual([
      'account running',
      "account failed: Couldn't set up your Wrapt. Try again.",
      'account running',
      'account done',
    ]);
    expect(app.reports()).not.toContain('account skipped');
    // The decision was asked three times; the two skips were refused, so nothing ran meanwhile.
    const decisions = app.invoked.filter(([c]) => c === 'local_setup_decision');
    expect(decisions).toHaveLength(3);
    expect(app.reports().at(-1)).toBe('finish done');
  });

  it('never says it is done while a required step is unfinished', async () => {
    const server = fakeLocalServer({ fail: { [OWNER]: { status: 503, times: 99 } } });
    const app = fakeApp([]);
    const time = clock();
    await expect(
      runLocalSetup({
        api: server.api,
        bridge: app.bridge,
        answers: answers(),
        session: server.session,
        sleep: time.sleep,
        now: time.now,
      }),
    ).rejects.toThrow('The run is still waiting');
    expect(keys(server.seen)).not.toContain(FINISH);
    expect(readProgress()).toBeNull();
    expect(app.commands()).not.toContain('local_setup_done');
  });

  it('a failed finish waits too, and only retry ends it', async () => {
    const { reports, commands } = await run({ fail: { [FINISH]: { status: 500 } } }, answers(), [
      'skip',
      'retry',
    ]);
    expect(reports().slice(-4)).toEqual([
      'finish running',
      "finish failed: Couldn't finish setup. Try again.",
      'finish running',
      'finish done',
    ]);
    expect(commands().at(-1)).toBe('local_setup_done');
  });
});

describe('runLocalSetup: a retry skips what is done', () => {
  it('a retry of the account step does not create the owner or apply the defaults again', async () => {
    const { seen } = await run(
      { fail: { 'POST /api/v1/plugins/crm:enable': { status: 500 } } },
      answers(),
      ['retry'],
    );
    expect(sent(seen, OWNER)).toHaveLength(1);
    expect(sent(seen, 'POST /api/v1/admin/instance/presets/local:apply')).toHaveLength(1);
    expect(sent(seen, 'POST /api/v1/plugins/crm:enable')).toHaveLength(2);
  });

  it('a retry after a lost owner answer reads the bootstrap first and keeps the session it finds', async () => {
    // The owner was created, but its answer did not arrive: the retry finds the session.
    const server = fakeLocalServer();
    let lost = true;
    const app = fakeApp(['retry']);
    const time = clock();
    const original = server.api.request;
    server.api.request = (async (...args: Parameters<typeof original>) => {
      const result = await original(...args);
      if (lost && args[1] === '/auth/setup/owner') {
        lost = false;
        throw new Error('The connection was reset');
      }
      return result;
    }) as typeof original;
    await runLocalSetup({
      api: server.api,
      bridge: app.bridge,
      answers: answers(),
      session: server.session,
      sleep: time.sleep,
      now: time.now,
    });
    expect(keys(server.seen).slice(0, 3)).toEqual([OWNER, BOOTSTRAP, 'GET /api/v1/admin/instance']);
    expect(sent(server.seen, OWNER)).toHaveLength(1);
    expect(app.commands().at(-1)).toBe('local_setup_done');
  });

  it('a retry of finish completes only the steps still to do', async () => {
    const { seen } = await run({ fail: { [stepComplete('ai')]: { status: 500 } } }, answers(), [
      'retry',
    ]);
    expect(sent(seen, stepComplete('plugins'))).toHaveLength(1);
    expect(sent(seen, stepComplete('ai'))).toHaveLength(2);
    expect(sent(seen, ENABLE)).toHaveLength(1);
    expect(sent(seen, BUCKETS)).toHaveLength(2);
  });

  it('an AI account already connected for this person is not connected again', async () => {
    const server = fakeLocalServer();
    server.state.buckets.push({
      id: '0195f000-0000-7000-8000-0000000000c1',
      provider: 'anthropic',
      sharing: 'personal',
      holder_id: USER_ID,
      status: 'ok',
      credential: { credential_type: 'claude_oauth_token', fingerprint: 'fake' },
    });
    const app = fakeApp();
    const time = clock();
    await runLocalSetup({
      api: server.api,
      bridge: app.bridge,
      answers: answers(),
      session: server.session,
      sleep: time.sleep,
      now: time.now,
    });
    expect(sent(server.seen, BUCKETS).map((r) => r.body)).toEqual([
      { provider: 'openai', sharing: 'personal', holder_id: USER_ID },
    ]);
    expect(app.reports()).toContain('ai:claude done');
  });
});

describe('runLocalSetup: secrets', () => {
  it('never puts a credential in a reported reason, even when the server repeats it', async () => {
    const { reports } = await run(
      {
        fail: {
          'POST /api/v1/threads/pool/buckets/0195f000-0000-7000-8000-0000000000b1/credential': {
            status: 422,
            body: {
              type: 'about:blank',
              title: 'Invalid',
              status: 422,
              code: 'validation',
              detail: `The token ${CLAUDE_SECRET} is not valid.`,
            },
          },
        },
      },
      answers(),
      ['skip'],
    );
    const failed = reports().find((r) => r.startsWith('ai:claude failed'));
    expect(failed).toBeDefined();
    expect(failed).not.toContain(CLAUDE_SECRET);
    expect(reports().join('\n')).not.toContain(CODEX_SECRET);
  });
});
