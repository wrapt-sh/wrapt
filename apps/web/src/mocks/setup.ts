import { http, HttpResponse, type HttpHandler } from 'msw';
import type { ChecklistView, InstanceView, SetupStep, SetupStepList } from '@/shell/setup/api';
import type {
  LocalRunnerRefusal,
  LocalRunnerState,
  LocalRunnerStatus,
} from '@/shell/setup/local-runner-types';
import type {
  DemoReport,
  DemoStatus,
  EnvironmentView,
  LocalRunnerView,
  PresetApplied,
  ProviderView,
  RunnerSummary,
  SignupPolicy,
} from '@/shell/setup/panel-api';
import { mockLocalMode, mockSingleUser } from './auth';
import {
  authenticate,
  authenticateUnsafe,
  etag,
  expectedVersion,
  jsonBody,
  problem,
  roleOf,
  versionConflict,
} from './http';
import { environmentView, MOCK_PRESETS } from './setup-fixtures';
import { mockState } from './state';
import { mockThreads } from './threads';

/**
 * The instance setup admin API (OS6c, OS6d, OS6f) and the sign-in provider list setup
 * reads (OS6g). Admin only. The instance name is the setting `system.instance_name`, so it is read and
 * written through the settings mock.
 */

const noStore = { 'Cache-Control': 'no-store' };

function problemWith(status: number, code: string, title: string, extension: object) {
  return HttpResponse.json(
    { type: `https://wrapt.example/problems/${code}`, title, status, code, ...extension },
    { status, headers: { 'Content-Type': 'application/problem+json' } },
  );
}

function requireAdmin(request?: Request): Response | undefined {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? undefined : problem(403, 'forbidden');
}

/** The instance name as the settings mock holds it. */
export function mockInstanceName(): string {
  const value = mockState.system.settings.find((s) => s.key === 'system.instance_name')?.effective;
  const name =
    typeof value === 'object' && value !== null ? (value as { name?: unknown }).name : '';
  return typeof name === 'string' && name !== '' ? name : 'Wrapt';
}

/** Whether an enabled seat bucket holds a credential that works (the `ai` step's "done"). */
function hasUsableAiAccount(): boolean {
  const { setup } = mockState;
  // `none` empties the seeded pool once, on the first read, so a first run has no AI account.
  if (setup.aiScenario === 'none' && !setup.aiScenarioApplied) {
    mockThreads.buckets.clear();
    setup.aiScenarioApplied = true;
  }
  return [...mockThreads.buckets.values()].some(
    (b) => b.credential != null && (b.status === 'ok' || b.status === 'cooling'),
  );
}

/**
 * The step list with the `ai` step's state read from the seat pool (unless it was dismissed), and
 * `sign_in` done in local mode: this computer is the sign-in, so no method is needed (the server's
 * rule, OV1b plan D6).
 */
function currentSteps(): SetupStep[] {
  const usable = hasUsableAiAccount();
  const localMode = mockLocalMode();
  return mockState.setup.steps.map((s) => {
    if (s.id === 'ai' && s.state !== 'dismissed')
      return { ...s, state: usable ? ('done' as const) : ('todo' as const) };
    if (s.id === 'sign_in' && localMode) return { ...s, state: 'done' as const };
    return s;
  });
}

const stepOf = (id: string): SetupStep | undefined => currentSteps().find((s) => s.id === id);

function instanceView(request: Request): InstanceView {
  const { setup } = mockState;
  const origin = request.headers.get('Origin') ?? new URL(request.url).origin;
  const publicOrigin = new URL(request.url).origin;
  const runnerReady = stepOf('runner')?.state === 'done';
  const aiReady = hasUsableAiAccount();
  return {
    name: mockInstanceName(),
    public_origin: publicOrigin,
    request_origin: origin,
    origin_matches: origin === publicOrigin,
    setup_state: setup.setupState,
    ...(setup.setupState === 'complete' && setup.completedAt !== null
      ? {
          completed_at: setup.completedAt,
          ...(setup.completedBy === null
            ? {}
            : { completed_by: { display_name: setup.completedBy } }),
        }
      : {}),
    local_mode: mockLocalMode(),
    single_user: mockSingleUser(),
    preset: setup.preset,
    preset_applied: setup.presetApplied,
    // `provider` is missing while no enabled seat bucket holds a working credential (OV1 A2).
    first_thread: {
      ready: runnerReady && aiReady,
      missing: [...(runnerReady ? [] : ['runner']), ...(aiReady ? [] : ['provider'])],
    },
  };
}

function checklist(): ChecklistView {
  const steps = currentSteps();
  const items = steps.filter((s) => s.state === 'todo');
  return {
    items,
    todo: items.length,
    done: steps.filter((s) => s.state === 'done').length,
    dismissed: steps.filter((s) => s.state === 'dismissed').length,
  };
}

// A server without plugins lists Loops alone, whose sample writes into Notes and adds nothing.
const DEMO_COUNTS: Record<string, number> = __WRAPT_CORE__ ? { loops: 0 } : { tasks: 12, notes: 5 };
const demoModules = Object.keys(DEMO_COUNTS);

function demoStatus(): DemoStatus {
  return {
    modules: demoModules.map((module) => ({
      module,
      enabled: true,
      error: null,
      tagged: mockState.setup.demo[module] ?? 0,
    })),
  };
}

function changeDemo(action: 'apply' | 'remove'): DemoReport {
  const { demo } = mockState.setup;
  return {
    modules: demoModules.map((module) => {
      const had = demo[module] ?? 0;
      if (action === 'apply') {
        const created = had === 0 ? (DEMO_COUNTS[module] ?? 0) : 0;
        demo[module] = had + created;
        return { module, created, error: null, kept: 0, removed: 0, skipped: null };
      }
      demo[module] = 0;
      return { module, created: 0, error: null, kept: 0, removed: had, skipped: null };
    }),
  };
}

const providerBody = (provider: ProviderView) =>
  HttpResponse.json(provider, { headers: { ...noStore, ...etag(provider.revision) } });

/** A sensitive write needs a recent sign-in (ADR-0009): the answer while `stepUpRequired` is on. */
const stepUpRefusal = () =>
  mockState.stepUpRequired
    ? problem(403, 'step_up_required', 'Confirm it is you', {
        detail: 'Sign in again to change how people sign in.',
      })
    : undefined;

function setProvider(request: Request, id: string, enabled: boolean): Response {
  const denied = requireAdmin(request) ?? stepUpRefusal();
  if (denied) return denied;
  const provider = mockState.setup.providers.find((p) => p.id === id);
  if (!provider) return problem(404, 'not_found');
  const expected = expectedVersion(request);
  if (expected instanceof Response) return expected;
  if (expected === undefined) return problem(428, 'precondition_required');
  if (expected !== provider.revision) return versionConflict({ version: provider.revision });
  // The server never leaves the instance without a way in: another enabled provider, or password
  // sign-in on (ADR-0120, OS6g-2: `409 last_sign_in_method_instance`).
  if (!enabled && provider.enabled && provider.kind !== 'password') {
    const others = mockState.setup.providers.filter((p) => p.id !== provider.id && p.enabled);
    const passwordOn =
      mockState.account.passwordEnabled && others.some((p) => p.kind === 'password');
    if (!passwordOn && !others.some((p) => p.kind !== 'password'))
      return problem(409, 'conflict', 'This is the last way to sign in', {
        reason: 'last_sign_in_method_instance',
      });
  }
  provider.enabled = enabled;
  provider.revision += 1;
  return providerBody(provider);
}

/** The local runner's reasons it cannot be switched on here, as OV2's stable codes. */
function localRunnerReasons(env: EnvironmentView): LocalRunnerRefusal[] {
  const reasons: LocalRunnerRefusal[] = [];
  if (env.members > 1)
    reasons.push({
      code: 'more_than_one_person',
      message: 'More than one person uses this instance.',
    });
  if (!env.public_origin_loopback)
    reasons.push({
      code: 'not_local_instance',
      message: 'This instance is not running on the computer you are using.',
    });
  if (env.as_root) reasons.push({ code: 'server_is_root', message: 'The server runs as root.' });
  if (env.in_container !== false)
    reasons.push({ code: 'server_in_container', message: 'The server runs in a container.' });
  const { git, tmux, node, claude, codex, opencode } = env.tools;
  if (!(git.found && tmux.found && node.found && (claude.found || codex.found || opencode.found)))
    reasons.push({ code: 'tools_missing', message: 'Missing tools: tmux.' });
  return reasons;
}

/** What the environment answers for the current scenario, without the local runner. */
function environmentNow(): EnvironmentView {
  const { setup } = mockState;
  const managed: RunnerSummary[] = setup.localRunner.enabled
    ? [{ name: 'managed-local', kind: 'host', enabled: true, default: true, announced: true }]
    : [];
  const view = environmentView(setup.environment, {
    members: setup.environment === 'server' ? 3 : 1,
    runners: managed,
    local_runner: null,
  });
  if (setup.localRunnerApi === 'absent') return view;
  const { state, last_error } = setup.localRunner;
  const reported: LocalRunnerView =
    state === 'off'
      ? { state: 'ready' }
      : state === 'failed'
        ? { state: 'failed', reason: last_error }
        : { state: state === 'starting' ? 'starting' : 'running' };
  return { ...view, local_runner: reported };
}

/**
 * `GET /admin/local-runner`. Reads move time on: the second read after `enable` shows `running`
 * (the first shows `starting`) and the first read after `disable` shows `off`. The answers of
 * `enable` and `disable` themselves do not.
 */
function localRunnerStatus(advance = false): LocalRunnerStatus {
  const { localRunner } = mockState.setup;
  if (advance && (localRunner.state === 'starting' || localRunner.state === 'stopping')) {
    localRunner.polls += 1;
    if (localRunner.polls >= (localRunner.state === 'starting' ? 2 : 1)) {
      localRunner.state = localRunner.state === 'starting' ? 'running' : 'off';
      syncRunnerStep();
    }
  }
  const reasons = localRunnerReasons(environmentNow());
  const state: LocalRunnerState = localRunner.state;
  return {
    available: reasons.length === 0,
    reasons,
    enabled: localRunner.enabled,
    state,
    last_error: localRunner.last_error,
    profile: 'managed-local',
  };
}

/** The `runner` step is done while the managed runner is on (an enabled profile exists). */
function syncRunnerStep(): void {
  const runner = mockState.setup.steps.find((s) => s.id === 'runner');
  if (!runner) return;
  runner.state = mockState.setup.localRunner.state === 'running' ? 'done' : 'todo';
}

/** OV2 not built: the same 404 a server without the route answers. */
const localRunnerAbsent = () =>
  mockState.setup.localRunnerApi === 'absent' ? problem(404, 'not_found') : undefined;

/** Admins only, and a 404 for anyone else (the environment and local-runner routes). */
function adminOr404(request?: Request): Response | undefined {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? undefined : problem(404, 'not_found');
}

const DOMAIN_MODES: readonly string[] = ['domain', 'approval'];

export const setupHandlers: HttpHandler[] = [
  http.get('/api/v1/admin/instance', ({ request }) => {
    const denied = requireAdmin();
    return denied ?? HttpResponse.json(instanceView(request), { headers: noStore });
  }),

  http.get('/api/v1/admin/instance/environment', () => {
    const denied = adminOr404();
    return denied ?? HttpResponse.json(environmentNow(), { headers: noStore });
  }),

  http.get('/api/v1/admin/local-runner', () => {
    const denied = adminOr404() ?? localRunnerAbsent();
    return denied ?? HttpResponse.json(localRunnerStatus(true), { headers: noStore });
  }),
  http.post('/api/v1/admin/local-runner\\:enable', async ({ request }) => {
    const denied = adminOr404(request) ?? localRunnerAbsent() ?? stepUpRefusal();
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    if (body['acknowledge'] !== true)
      return problem(409, 'conflict', 'Confirm what this does', {
        reason: 'acknowledgement_required',
      });
    const { localRunner } = mockState.setup;
    if (localRunner.enabled) return HttpResponse.json(localRunnerStatus(), { headers: noStore });
    const reasons = localRunnerReasons(environmentNow());
    const [first] = reasons;
    if (first)
      return problemWith(409, 'conflict', 'This instance cannot run threads locally', {
        detail: first.message,
        reason: first.code,
        reasons,
      });
    localRunner.enabled = true;
    localRunner.polls = 0;
    if (localRunner.failWith !== null) {
      localRunner.state = 'failed';
      localRunner.last_error = localRunner.failWith;
    } else {
      localRunner.state = 'starting';
      localRunner.last_error = null;
    }
    syncRunnerStep();
    return HttpResponse.json(localRunnerStatus(), { headers: noStore });
  }),
  http.post('/api/v1/admin/local-runner\\:disable', ({ request }) => {
    const denied = adminOr404(request) ?? localRunnerAbsent() ?? stepUpRefusal();
    if (denied) return denied;
    const { localRunner } = mockState.setup;
    if (localRunner.enabled) {
      localRunner.enabled = false;
      localRunner.polls = 0;
      localRunner.state = localRunner.state === 'running' ? 'stopping' : 'off';
      localRunner.last_error = null;
      syncRunnerStep();
    }
    return HttpResponse.json(localRunnerStatus(), { headers: noStore });
  }),

  http.get('/api/v1/admin/instance/steps', () => {
    const denied = requireAdmin();
    const body: SetupStepList = { items: currentSteps() };
    return denied ?? HttpResponse.json(body, { headers: noStore });
  }),

  http.get('/api/v1/admin/instance/checklist', () => {
    const denied = requireAdmin();
    return denied ?? HttpResponse.json(checklist(), { headers: noStore });
  }),

  http.get('/api/v1/admin/instance/presets', () => {
    const denied = requireAdmin();
    return denied ?? HttpResponse.json({ items: MOCK_PRESETS }, { headers: noStore });
  }),

  http.post('/api/v1/admin/instance/presets/:id\\:apply', ({ request, params }) => {
    const denied = requireAdmin(request);
    if (denied) return denied;
    const preset = MOCK_PRESETS.find((p) => p.id === params['id']);
    if (!preset) return problem(404, 'not_found');
    // Applying is idempotent: the first apply records it, a repeat changes nothing.
    const again = mockState.setup.presetApplied && mockState.setup.preset === preset.id;
    mockState.setup.preset = preset.id;
    mockState.setup.presetApplied = true;
    const body: PresetApplied = {
      preset: preset.id,
      plugins: preset.plugins.map((id) => ({ id, outcome: again ? 'unchanged' : 'enabled' })),
    };
    return HttpResponse.json(body, { headers: noStore });
  }),

  http.post('/api/v1/admin/instance/steps/:id\\:complete', ({ request, params }) => {
    const denied = requireAdmin(request);
    if (denied) return denied;
    const found = mockState.setup.steps.find((s) => s.id === String(params['id']));
    if (!found) return problem(404, 'not_found');
    found.state = 'done';
    return HttpResponse.json(found, { headers: noStore });
  }),

  http.post('/api/v1/admin/instance/setup\\:complete', ({ request }) => {
    const denied = requireAdmin(request);
    if (denied) return denied;
    const missing = currentSteps()
      .filter((s) => s.required && s.state === 'todo')
      .map((s) => s.id);
    if (missing.length > 0)
      return problemWith(409, 'onboarding_incomplete', 'Finish the required steps', { missing });
    mockState.setup.setupState = 'complete';
    mockState.setup.completedAt = new Date().toISOString();
    const finisher = authenticateUnsafe(request);
    mockState.setup.completedBy =
      finisher instanceof Response ? null : finisher.user.user.display_name;
    return HttpResponse.json(instanceView(request), { headers: noStore });
  }),

  http.get('/api/v1/admin/auth-providers', () => {
    const denied = requireAdmin();
    return (
      denied ??
      HttpResponse.json(
        { items: [...mockState.setup.providers].sort((a, b) => a.display_order - b.display_order) },
        { headers: noStore },
      )
    );
  }),
  http.post('/api/v1/admin/auth-providers/:id\\:enable', ({ request, params }) =>
    setProvider(request, String(params['id']), true),
  ),
  http.post('/api/v1/admin/auth-providers/:id\\:disable', ({ request, params }) =>
    setProvider(request, String(params['id']), false),
  ),

  http.get('/api/v1/admin/signup', () => {
    const denied = requireAdmin();
    const policy = mockState.setup.signup;
    return (
      denied ?? HttpResponse.json(policy, { headers: { ...noStore, ...etag(policy.revision) } })
    );
  }),
  http.patch('/api/v1/admin/signup', async ({ request }) => {
    const denied = requireAdmin(request) ?? stepUpRefusal();
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const policy = mockState.setup.signup;
    // OV1b plan D8: while Wrapt has no account, only `closed` is allowed.
    if (mockLocalMode() && body['mode'] !== 'closed')
      return problem(409, 'account_required', 'Create your account first');
    const expected = expectedVersion(request);
    if (expected instanceof Response) return expected;
    if (expected === undefined) return problem(428, 'precondition_required');
    if (expected !== policy.revision) return versionConflict({ version: policy.revision });
    const mode = body['mode'];
    if (typeof mode === 'string' && DOMAIN_MODES.includes(mode) && !policy.verification_available)
      return problem(409, 'conflict', 'Cannot verify addresses', {
        reason: 'verification_unavailable',
      });
    const next: SignupPolicy = {
      ...policy,
      ...(typeof mode === 'string' ? { mode: mode as SignupPolicy['mode'] } : {}),
      ...(Array.isArray(body['domains'])
        ? { domains: body['domains'].filter((d): d is string => typeof d === 'string') }
        : {}),
      ...(typeof body['domain_role'] === 'string'
        ? { domain_role: body['domain_role'] as SignupPolicy['domain_role'] }
        : {}),
      revision: policy.revision + 1,
      updated_at: new Date().toISOString(),
    };
    mockState.setup.signup = next;
    return HttpResponse.json(next, { headers: { ...noStore, ...etag(next.revision) } });
  }),

  http.get('/api/v1/admin/demo', () => {
    const denied = requireAdmin();
    return denied ?? HttpResponse.json(demoStatus(), { headers: noStore });
  }),
  http.post('/api/v1/admin/demo\\:apply', ({ request }) => {
    const denied = requireAdmin(request);
    return denied ?? HttpResponse.json(changeDemo('apply'), { headers: noStore });
  }),
  http.post('/api/v1/admin/demo\\:remove', ({ request }) => {
    const denied = requireAdmin(request);
    return denied ?? HttpResponse.json(changeDemo('remove'), { headers: noStore });
  }),
];
