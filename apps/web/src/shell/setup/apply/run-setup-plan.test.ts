import { describe, expect, it } from 'vitest';
import {
  fakeLocalServer,
  runnerStatus,
  SETUP_CODE,
  USER_ID,
  type FakeServerOptions,
  type SeenRequest,
} from '../local/test-server';
import {
  acknowledgeFolders,
  blankPlan,
  blankSecrets,
  withUse,
  type SetupPlan,
  type SetupSecrets,
} from '../plan/plan';
import { ACCOUNT_ORDER, setupSteps } from '../plan/steps';
import { LOGIN_LOST } from './connect';
import { runSetupPlan, type Decision, type SetupRun, type StepReport } from './run-setup-plan';

const PASSWORD = ['fictional', 'password', '1'].join('-');
const CLAUDE = 'sk-ant-oat01-fictional-token';
const ANTHROPIC = 'sk-ant-api03-fictional-key-0001';

const ADMIN = 'POST /auth/setup/admin';
const OWNER = 'POST /auth/setup/owner';
const EXCHANGE = 'POST /auth/setup/exchange';
const OPTIONS = 'GET /auth/options';
const BOOTSTRAP = 'GET /api/v1/bootstrap';
const BUCKETS = 'POST /api/v1/threads/pool/buckets';
const PAYER = 'PATCH /api/v1/admin/ai-payer';
const NAME = 'PATCH /api/v1/admin/settings/system.instance_name';
const INVITES = 'POST /api/v1/admin/invites';
const ENABLE = 'POST /api/v1/admin/local-runner:enable';
const COMPLETE = 'POST /api/v1/admin/instance/setup:complete';

const solo = acknowledgeFolders(withUse(blankPlan(), 'solo'));
const account = {
  name: 'Maya Lind',
  email: 'maya.lind@wrapt.example',
  team: '',
  viaProvider: false,
};
const always: SetupPlan = { ...withUse(blankPlan(), 'always'), account };
const team: SetupPlan = {
  ...withUse(blankPlan(), 'team'),
  account: { ...account, team: 'Example Co' },
  payer: 'company_account',
  invites: ['lena.brandt@wrapt.example', 'omar.said@wrapt.example'],
};

const secretsOf = (over: Partial<SetupSecrets> = {}): SetupSecrets => ({
  ...blankSecrets(),
  password: PASSWORD,
  ...over,
});

/** Runs a plan with the person's decisions in turn; more failures than decisions fail the test. */
async function run(
  plan: SetupPlan,
  secrets: SetupSecrets = secretsOf(),
  options: FakeServerOptions = {},
  decisions: Decision[] = [],
  over: Partial<SetupRun> = {},
) {
  const server = fakeLocalServer(options);
  const queue = [...decisions];
  const reports: StepReport[] = [];
  let at = 0;
  const result = await runSetupPlan({
    api: server.api,
    session: server.session,
    plan,
    secrets,
    report: (report) => {
      reports.push(report);
    },
    decide: () => {
      const next = queue.shift();
      return next === undefined
        ? Promise.reject(new Error(`No decision for ${JSON.stringify(reports.at(-1))}`))
        : Promise.resolve(next);
    },
    sleep: (ms) => {
      at += ms;
      return Promise.resolve();
    },
    now: () => at,
    ...over,
  });
  return { ...server, reports, result, secrets };
}

const keys = (seen: readonly SeenRequest[]) => seen.map((r) => r.key);
const writes = (seen: readonly SeenRequest[]) => keys(seen).filter((k) => !k.startsWith('GET '));
const sent = (seen: readonly SeenRequest[], key: string) => seen.filter((r) => r.key === key);
const states = (reports: readonly StepReport[], id: string) =>
  reports.filter((r) => r.id === id).map((r) => r.state);
const failures = (reports: readonly StepReport[]) =>
  reports.flatMap((r) => (r.state === 'failed' ? [{ id: r.id, ...r.failure }] : []));
const retry: Decision = { kind: 'retry' };
const skip: Decision = { kind: 'skip' };

describe('runSetupPlan: each way to use Wrapt (T5)', () => {
  it('just me: the owner without an account, folders, and setup left for the first project', async () => {
    const { seen, reports } = await run(solo, secretsOf({ credentials: { claude: CLAUDE } }));
    expect(keys(seen)[0]).toBe(OWNER);
    expect(keys(seen)).not.toContain(ADMIN);
    expect(sent(seen, ENABLE)).toHaveLength(1);
    expect(sent(seen, BUCKETS)[0]?.body).toMatchObject({ sharing: 'personal', holder_id: USER_ID });
    // The first project's Continue ends setup in a browser (plan D5).
    expect(keys(seen)).not.toContain(COMPLETE);
    expect(failures(reports)).toEqual([]);
  });

  it('just me, always on: the account, its preset, no folders and nobody to pay for', async () => {
    const { seen, state } = await run(always);
    expect(sent(seen, ADMIN)[0]?.body).toEqual({
      email: 'maya.lind@wrapt.example',
      display_name: 'Maya Lind',
      preset: 'personal',
      password: PASSWORD,
    });
    expect(writes(seen).some((k) => /local-runner|ai-payer|invites|settings/.test(k))).toBe(false);
    expect(state.signup).toBe('closed');
    expect(state.steps.get('runner')).toBe('todo');
  });

  it('a team with a company account: its name, a seat of the company, who pays, then the invites', async () => {
    const { seen, state, result } = await run(team, secretsOf({ credentials: { claude: CLAUDE } }));
    expect(sent(seen, ADMIN)[0]?.body).toMatchObject({ preset: 'company' });
    expect(state.name).toBe('Example Co');
    expect(state.signup).toBe('invite');
    expect(sent(seen, BUCKETS)[0]?.body).toMatchObject({ sharing: 'org_seat', holder_id: USER_ID });
    expect(sent(seen, PAYER).map((r) => r.body)).toEqual([{ choice: 'company_account' }]);
    expect(sent(seen, INVITES).map((r) => r.body)).toEqual([
      { emails: team.invites, role: 'member' },
    ]);
    const order = [BUCKETS, PAYER, INVITES].map((k) => keys(seen).indexOf(k));
    expect(order).toEqual([...order].sort((a, b) => a - b));
    expect(result.invites.map((i) => i.link)).toEqual(
      team.invites.map((email) => `https://wrapt.example/invite#hrn_inv_${email}`),
    );
  });

  it('a team with pooled seats: the acceptance goes along, and the account stays personal', async () => {
    const plan: SetupPlan = { ...team, payer: 'pooled_seats', payerAccepted: true };
    const { seen } = await run(plan, secretsOf({ credentials: { claude: CLAUDE } }));
    expect(sent(seen, BUCKETS)[0]?.body).toMatchObject({ sharing: 'personal' });
    const body = sent(seen, PAYER)[0]?.body as { choice: string; acceptance: { note: string } };
    expect(body.choice).toBe('pooled_seats');
    expect(body.acceptance.note).toContain('shared by everyone');
  });

  it('a company account that was not added: neither who pays nor invites are asked of the server', async () => {
    const { seen, reports } = await run(team);
    expect(writes(seen).some((k) => /ai-payer|invites/.test(k))).toBe(false);
    expect(reports.some((r) => r.id === 'payer' || r.id === 'invites')).toBe(false);
  });

  it('a company account that was refused and passed: who pays and the invites are passed too', async () => {
    const { seen, reports } = await run(
      team,
      secretsOf({ credentials: { claude: CLAUDE } }),
      { check: { anthropic: { status: 'unhealthy' } } },
      [skip],
    );
    expect(states(reports, 'payer')).toEqual(['skipped']);
    expect(states(reports, 'invites')).toEqual(['skipped']);
    expect(writes(seen).some((k) => /ai-payer|invites/.test(k))).toBe(false);
  });

  it('sends the CSRF token with every write after the account', async () => {
    const { seen } = await run(team, secretsOf({ credentials: { claude: CLAUDE } }));
    const later = seen.filter((r) => !r.key.startsWith('GET ') && !r.key.includes('/auth/'));
    expect(later.length).toBeGreaterThan(8);
    expect(later.every((r) => r.csrf !== null)).toBe(true);
  });

  it.each([
    ['solo', solo],
    ['always', always],
    ['team', team],
    ['team without an account', { ...team, payer: 'pooled_seats' as const, payerAccepted: true }],
  ])('%s: reports the steps that Review listed, in that order (T3)', async (_name, plan) => {
    const credentials = { claude: CLAUDE, 'opencode-anthropic': ANTHROPIC };
    const { reports } = await run(plan, secretsOf({ credentials }));
    const listed = setupSteps(
      plan,
      ACCOUNT_ORDER.filter((a) => a in credentials),
    ).map((s) => s.id);
    expect(reports.filter((r) => r.state === 'running').map((r) => r.id)).toEqual(listed);
    expect(reports.filter((r) => r.state === 'done').map((r) => r.id)).toEqual(listed);
  });
});

describe('runSetupPlan: folders need the acknowledgement of this run (T6b)', () => {
  it('a plan without it enables nothing, whatever the server recorded', async () => {
    const plan = withUse(blankPlan(), 'solo');
    const { seen, reports } = await run(plan, secretsOf(), { signedIn: true }, [], {
      signedIn: true,
    });
    expect(keys(seen).some((k) => k.includes('local-runner'))).toBe(false);
    expect(reports.some((r) => r.id === 'agents')).toBe(false);
  });
});

describe('runSetupPlan: the setup session and the account (T6)', () => {
  const expired: FakeServerOptions = { setupSession: 'expired' };

  it('a session that ran out: the code in memory is exchanged once, and setup goes on', async () => {
    const { seen, reports } = await run(always, secretsOf({ code: SETUP_CODE }), expired);
    expect(keys(seen).slice(0, 5)).toEqual([ADMIN, OPTIONS, EXCHANGE, ADMIN, BOOTSTRAP]);
    expect(failures(reports)).toEqual([]);
  });

  it('without a code in memory the step asks for it, and a good one goes on', async () => {
    const { seen, reports, state } = await run(always, secretsOf(), expired, [
      { kind: 'retry', code: SETUP_CODE },
    ]);
    expect(failures(reports)).toEqual([
      {
        id: 'account',
        ask: 'code',
        reason:
          'Your setup session ran out. Enter the setup code again; your answers are still here.',
      },
    ]);
    expect(sent(seen, EXCHANGE).map((r) => r.body)).toEqual([{ token: SETUP_CODE }]);
    expect(state.owner).toBe(true);
    expect(states(reports, 'finish')).toEqual(['running', 'done']);
  });

  it('a refused code is asked for again and never tried twice', async () => {
    const { seen, reports } = await run(always, secretsOf({ code: 'wsetup_old' }), expired, [
      { kind: 'retry', code: SETUP_CODE },
    ]);
    expect(failures(reports).map((f) => f.ask)).toEqual(['code']);
    expect(sent(seen, EXCHANGE).map((r) => r.body)).toEqual([
      { token: 'wsetup_old' },
      { token: SETUP_CODE },
    ]);
  });

  it('a good code whose exchange failed on the way is tried again, with no new code', async () => {
    const { seen, reports, state } = await run(
      always,
      secretsOf({ code: SETUP_CODE }),
      { ...expired, fail: { [EXCHANGE]: { status: 503, body: { error: 'unavailable' } } } },
      [retry],
    );
    expect(failures(reports).map((f) => f.ask)).toEqual(['none']);
    expect(sent(seen, EXCHANGE)).toHaveLength(2);
    expect(state.owner).toBe(true);
  });

  it('a code that was refused is sent again when the person types it again', async () => {
    const { seen, reports, state } = await run(
      always,
      secretsOf({ code: SETUP_CODE }),
      { ...expired, fail: { [EXCHANGE]: { status: 403, body: { error: 'invalid_or_expired' } } } },
      [{ kind: 'retry', code: SETUP_CODE }],
    );
    expect(failures(reports).map((f) => f.ask)).toEqual(['code']);
    expect(sent(seen, EXCHANGE)).toHaveLength(2);
    expect(state.owner).toBe(true);
  });

  it('a name that the server refuses is asked for under the step, and the account gets the new one', async () => {
    const { seen, reports } = await run(
      always,
      secretsOf(),
      { fail: { [ADMIN]: { status: 422, body: { error: 'invalid_name' } } } },
      [{ kind: 'retry', name: 'Maya' }],
    );
    expect(failures(reports)).toEqual([
      { id: 'account', ask: 'name', reason: 'Wrapt cannot use this name. Type another one.' },
    ]);
    expect(sent(seen, ADMIN).at(-1)?.body).toMatchObject({ display_name: 'Maya' });
  });

  it("a team's name that the server refuses is corrected after the account exists", async () => {
    const { seen, reports, state } = await run(
      { ...team, payer: 'pooled_seats', payerAccepted: true, invites: [] },
      secretsOf(),
      { fail: { [NAME]: { status: 422, body: { code: 'validation_failed', status: 422 } } } },
      [{ kind: 'retry', team: 'Example' }],
    );
    expect(failures(reports)).toEqual([
      {
        id: 'account',
        ask: 'team',
        reason: 'Wrapt cannot use this name for your team. Type another one.',
      },
    ]);
    expect(sent(seen, ADMIN)).toHaveLength(1);
    expect(state.name).toBe('Example');
  });

  it('never exchanges a code once an administrator exists: the person signs in', async () => {
    const decisions = [new Error('stop')];
    const server = fakeLocalServer({ adminExists: true });
    const reports: StepReport[] = [];
    await expect(
      runSetupPlan({
        api: server.api,
        session: server.session,
        plan: always,
        secrets: secretsOf({ code: SETUP_CODE }),
        report: (r) => {
          reports.push(r);
        },
        decide: () => Promise.reject(decisions[0] ?? new Error('none')),
      }),
    ).rejects.toThrow('stop');
    expect(keys(server.seen)).not.toContain(EXCHANGE);
    expect(failures(reports)).toEqual([
      {
        id: 'account',
        ask: 'sign-in',
        reason: 'Your account is ready. Sign in with it to go on.',
      },
    ]);
  });

  it('the account was created but its answer was lost: a retry finds it and creates no second', async () => {
    const server = fakeLocalServer();
    const request = server.api.request;
    let lost = true;
    server.api.request = (async (...args: Parameters<typeof request>) => {
      const result = await request(...args);
      if (lost && args[1] === '/auth/setup/admin') {
        lost = false;
        throw new Error('The connection was reset');
      }
      return result;
    }) as typeof request;
    await runSetupPlan({
      api: server.api,
      session: server.session,
      plan: always,
      secrets: secretsOf(),
      report: () => undefined,
      decide: () => Promise.resolve(retry),
    });
    expect(sent(server.seen, ADMIN)).toHaveLength(1);
    expect(keys(server.seen).slice(0, 2)).toEqual([ADMIN, BOOTSTRAP]);
  });

  it("with the server's sign-in the page leaves for it and nothing else is sent", async () => {
    const plan: SetupPlan = { ...always, account: { ...account, viaProvider: true } };
    const server = fakeLocalServer();
    let left = '';
    void runSetupPlan({
      api: server.api,
      session: server.session,
      plan,
      secrets: secretsOf({ password: '' }),
      report: () => undefined,
      decide: () => Promise.resolve(retry),
      leave: (to) => {
        left = to;
      },
    });
    await expect.poll(() => left).toBe('/auth/login/start');
    expect(sent(server.seen, ADMIN)[0]?.body).toMatchObject({ provider: true });
    expect(sent(server.seen, ADMIN)[0]?.body).not.toHaveProperty('password');
    expect(keys(server.seen)).toEqual([ADMIN]);
  });

  it('a weak password is named by the server, under the step', async () => {
    const { reports } = await run(
      always,
      secretsOf(),
      {
        fail: {
          [ADMIN]: {
            status: 422,
            body: { error: 'invalid_password', code: 'password_too_common' },
          },
        },
      },
      [{ kind: 'retry', password: 'another-fictional-1' }],
    );
    expect(failures(reports)[0]).toMatchObject({ id: 'account', ask: 'password' });
  });
});

describe('runSetupPlan: a failure waits, and a retry repeats nothing that is done (T6)', () => {
  const everything = () => secretsOf({ credentials: { claude: CLAUDE } });
  const LATER: [string, string][] = [
    ['account', 'GET /api/v1/plugins'],
    ['account', 'POST /api/v1/admin/instance/presets/company:apply'],
    ['ai:claude', BUCKETS],
    ['payer', PAYER],
    ['invites', INVITES],
    ['finish', 'GET /api/v1/admin/instance/steps'],
  ];

  it.each(LATER)('%s: %s fails once, and Try again goes on', async (id, key) => {
    const { seen, reports, state } = await run(
      team,
      everything(),
      { fail: { [key]: { status: 500 } } },
      [retry],
    );
    expect(failures(reports).map((f) => f.id)).toEqual([id]);
    expect(states(reports, id)).toEqual(['running', 'failed', 'running', 'done']);
    expect(sent(seen, ADMIN)).toHaveLength(1);
    expect(state.buckets).toHaveLength(1);
    expect(state.invited).toEqual(team.invites);
    // `instance` belongs to the preset's defaults, which are written again as one group.
    const last = keys(seen).filter((k) => /(?<!instance):complete$/.test(k));
    expect(new Set(last).size).toBe(last.length);
  });

  it.each(['account', 'finish'])('%s is required: "Continue without it" is refused', async (id) => {
    const key = id === 'account' ? 'GET /api/v1/plugins' : 'GET /api/v1/admin/instance/steps';
    const { reports } = await run(always, secretsOf(), { fail: { [key]: { status: 500 } } }, [
      skip,
      retry,
    ]);
    expect(states(reports, id)).toEqual(['running', 'failed', 'running', 'done']);
  });

  it('a refused login is asked for again, and the new one goes into the same account', async () => {
    const { seen, reports } = await run(
      always,
      everything(),
      {
        fail: {
          'POST /api/v1/threads/pool/buckets/0195f000-0000-7000-8000-0000000000b1/credential': {
            status: 422,
            body: { title: 'Invalid', status: 422, code: 'validation', detail: 'Not a token.' },
          },
        },
      },
      [{ kind: 'retry', secret: 'sk-ant-oat01-fictional-second' }],
    );
    expect(failures(reports)).toEqual([
      { id: 'ai:claude', ask: 'credential', reason: 'Not a token.' },
    ]);
    expect(sent(seen, BUCKETS)).toHaveLength(1);
    const pasted = seen.filter((r) => r.key.endsWith('/credential')).map((r) => r.body);
    expect(pasted.at(-1)).toMatchObject({ secret: 'sk-ant-oat01-fictional-second' });
  });

  it('a second run after a first one writes nothing', async () => {
    const secrets = everything();
    const first = await run(team, secrets);
    const before = first.seen.length;
    await runSetupPlan({
      api: first.api,
      session: first.session,
      plan: team,
      secrets: everything(),
      signedIn: true,
      report: () => undefined,
      decide: () => Promise.reject(new Error('nothing should fail')),
    });
    expect(writes(first.seen.slice(before))).toEqual([]);
  });

  it('a login that a reload lost is asked for again, once, unless its account works', async () => {
    const first = await run(always, secretsOf(), {}, [{ kind: 'retry', secret: CLAUDE }], {
      pasted: ['claude'],
    });
    expect(failures(first.reports)).toEqual([
      { id: 'ai:claude', reason: LOGIN_LOST, ask: 'credential' },
    ]);
    expect(sent(first.seen, BUCKETS)).toHaveLength(1);
    // The same server again: the account works now, so nothing is asked.
    const reports: StepReport[] = [];
    await runSetupPlan({
      api: first.api,
      session: first.session,
      plan: always,
      secrets: blankSecrets(),
      pasted: ['claude'],
      signedIn: true,
      report: (report) => {
        reports.push(report);
      },
      decide: () => Promise.reject(new Error('nothing to decide')),
    });
    expect(states(reports, 'ai:claude')).toEqual(['running', 'done']);
  });

  it('invites only the people who have no open invite', async () => {
    const { seen } = await run(team, everything(), { invited: ['lena.brandt@wrapt.example'] });
    expect(sent(seen, INVITES)[0]?.body).toMatchObject({ emails: ['omar.said@wrapt.example'] });
  });

  it('says what the server still needs before the first invite, and can go on without', async () => {
    const { reports } = await run(
      team,
      everything(),
      {
        fail: {
          [INVITES]: {
            status: 409,
            body: {
              title: 'x',
              status: 409,
              code: 'first_invite_checklist_incomplete',
              items: [{ id: 'address' }],
            },
          },
        },
      },
      [skip],
    );
    expect(failures(reports)[0]).toEqual({
      id: 'invites',
      ask: 'none',
      reason:
        'People cannot be invited yet: this Wrapt needs a public HTTPS address. Invite them later in Admin › Users.',
    });
    expect(states(reports, 'finish')).toEqual(['running', 'done']);
  });

  it('asks for a recent sign-in when a step needs one', async () => {
    const { reports } = await run(
      { ...team, payer: 'pooled_seats', payerAccepted: true },
      secretsOf(),
      { fail: { [PAYER]: { status: 403, body: { status: 403, code: 'step_up_required' } } } },
      [retry],
    );
    expect(failures(reports)[0]).toMatchObject({ id: 'payer', ask: 'step-up' });
  });

  it('completes the steps of the older checklist that setup did', async () => {
    const { state } = await run(solo, everything());
    expect(Object.fromEntries(state.steps)).toEqual({
      instance: 'done',
      plugins: 'done',
      runner: 'done',
      ai: 'done',
    });
  });

  it('waits for the runner to become available', async () => {
    const missing = runnerStatus({
      available: false,
      reasons: [{ code: 'tools_missing', message: 'Missing tools: claude.' }],
    });
    const { seen } = await run(solo, secretsOf(), {
      runner: [missing, runnerStatus(), runnerStatus({ enabled: true, state: 'running' })],
    });
    expect(sent(seen, ENABLE)).toHaveLength(1);
  });
});

describe('runSetupPlan: secrets (T7)', () => {
  it('drops each credential when its step is over, and the password and the code with the account', async () => {
    const secrets = secretsOf({
      code: SETUP_CODE,
      credentials: { claude: CLAUDE, 'opencode-anthropic': ANTHROPIC },
    });
    await run(always, secrets);
    expect(secrets).toEqual(blankSecrets());
  });

  it('never repeats a secret, even when the server does', async () => {
    const echo = (detail: string) => ({
      status: 422,
      body: { title: 'Invalid', status: 422, code: 'validation', detail },
    });
    const { reports } = await run(
      always,
      secretsOf({ code: SETUP_CODE, credentials: { claude: CLAUDE } }),
      {
        fail: {
          'GET /api/v1/plugins': echo(`Bad ${PASSWORD} and ${SETUP_CODE}`),
          'POST /api/v1/threads/pool/buckets/0195f000-0000-7000-8000-0000000000b1/credential': echo(
            `The token ${CLAUDE} is not valid.`,
          ),
        },
      },
      [retry, { kind: 'retry', secret: ANTHROPIC }],
    );
    const text = JSON.stringify(reports);
    for (const secret of [PASSWORD, SETUP_CODE, CLAUDE, ANTHROPIC])
      expect(text).not.toContain(secret);
    expect(text).toContain('…');
  });
});
