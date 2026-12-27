import type {
  LimaError,
  LimaImageSource,
  LimaRefusal,
  LimaRunnerState,
  LimaRunnerStatus,
  LimaSizes,
  LimaStep,
  LimaStepId,
} from '@wrapt/api-client/platform';
import { http, HttpResponse, type HttpHandler } from 'msw';
import { authenticate, authenticateUnsafe, jsonBody, problem, roleOf } from './http';
import { mockRunners } from './runners';
import { mockState } from './state';

/**
 * The Lima VM on this computer (OV4i): `GET /admin/lima-runner`, `:setup` and `:disable`, as a
 * small state machine like OV2's local-runner mock. Reads move time on: each read while
 * `setting_up` completes a step, the read after the last one shows `running`, and the read after
 * `:disable` shows `off`. While the runner exists (`starting`, `running`, `stopping`) the mock
 * keeps a `managed-lima` profile in the runner list, as the mockup's `rnlSync()` does.
 *
 * `controller_failed` is a runner that stopped after a finished setup: state `failed` with every
 * step done and the error code `controller`. Its phase is still on, so the runner is listed,
 * `:setup` answers `lima_runner_on`, and `:disable` turns it off and clears the error.
 *
 * `localStorage['wrapt.mock.lima-runner']` picks a fixed scenario for stories and visual tests;
 * a fixed scenario does not advance on reads (a `:setup` or `:disable` from it starts the machine). Administrators
 * only, and a 404 for anyone else (the other admin mocks of the setup screens do the same).
 */

/** The scenario a story or a visual spec picks: `localStorage['wrapt.mock.lima-runner']`. */
export const MOCK_LIMA_RUNNER_KEY = 'wrapt.mock.lima-runner';

export const LIMA_STEPS: readonly LimaStepId[] = [
  'lima',
  'vm',
  'guard',
  'plane',
  'image',
  'runner',
];

const PROFILE = 'managed-lima';
const VM = 'wrapt-lima';

/** Why Lima cannot be set up, with the server's sentences (`lima_runner.rs`, `LimaFacts::facts`). */
const REASONS = {
  unsupported_os:
    'A Lima VM on this computer is for Macs. Add another kind of runner with Add a machine.',
  unsupported_mac: 'The Lima VM needs a Mac with Apple silicon.',
  no_virtualization:
    'This Mac cannot run virtual machines. Virtualization is off or not available here.',
  lima_missing:
    'Lima is not installed on this Mac. Coming later: the Wrapt installer for Mac sets it up.',
  lima_version: 'Wrapt needs Lima 2.2 or later (before 3). This Mac has 1.2.1.',
  thread_image_unavailable:
    'This install has no thread image to put in the VM yet. It comes with a published release.',
} as const;

type ReasonCode = keyof typeof REASONS;

const SCENARIOS = [
  'off',
  'source',
  'published',
  'setting_up',
  'failed',
  'controller_failed',
  'starting',
  'running',
  'stopping',
  ...(Object.keys(REASONS) as ReasonCode[]),
] as const;

export type MockLimaScenario = (typeof SCENARIOS)[number];

const FAILED_MESSAGE =
  'The VM has 9 GB free; building the thread image needs 13 GB. Free space in the VM, or make its disk larger, then try again.';

const CONTROLLER_MESSAGE = 'The VM is not running.';

const DEFAULT_SIZES: LimaSizes = { cpus: 4, memory_gib: 8, disk_gib: 60 };

interface LimaMock {
  state: LimaRunnerState;
  /** The step that runs (while `setting_up`) or failed (while `failed`). */
  step: number;
  /** When that step began, in ms; `null` reads as "just now" (a scenario sets it four minutes back). */
  startedAt: number | null;
  /** A fixed scenario does not advance on reads. */
  fixed: boolean;
  reason: ReasonCode | null;
  image: LimaImageSource;
  sizes: LimaSizes;
  lastError: LimaError | null;
}

/** One state per mock world: `resetMockState` replaces `mockState.setup`, which keys it. */
const worlds = new WeakMap<object, LimaMock>();

function stored(): string | null {
  try {
    return globalThis.localStorage.getItem(MOCK_LIMA_RUNNER_KEY);
  } catch {
    return null;
  }
}

function fromScenario(name: MockLimaScenario | undefined): LimaMock {
  const base: LimaMock = {
    state: 'off',
    step: 0,
    startedAt: null,
    fixed: name !== undefined,
    reason: null,
    image: 'source',
    sizes: { ...DEFAULT_SIZES },
    lastError: null,
  };
  switch (name) {
    case undefined:
    case 'off':
    case 'source':
      return base;
    case 'published':
      return { ...base, image: 'published' };
    case 'setting_up':
      return { ...base, state: 'setting_up', step: 4, startedAt: Date.now() - 4 * 60_000 };
    case 'failed':
      return {
        ...base,
        state: 'failed',
        step: 4,
        startedAt: Date.now() - 4 * 60_000,
        lastError: { code: 'image_build_failed', message: FAILED_MESSAGE, step: 'image' },
      };
    case 'controller_failed':
      return {
        ...base,
        state: 'failed',
        step: LIMA_STEPS.length,
        lastError: { code: 'controller', message: CONTROLLER_MESSAGE, step: null },
      };
    case 'starting':
    case 'running':
    case 'stopping':
      return { ...base, state: name };
    default:
      return {
        ...base,
        reason: name,
        image: name === 'thread_image_unavailable' ? 'none' : 'source',
      };
  }
}

function world(): LimaMock {
  const key = mockState.setup;
  let found = worlds.get(key);
  if (!found) {
    const raw = stored();
    found = fromScenario(SCENARIOS.find((s) => s === raw));
    worlds.set(key, found);
  }
  return found;
}

/** The runner profile the mock adds while the Lima runner exists (a shared Docker backend). */
function limaRunner(): (typeof mockRunners.runners)[number] {
  return {
    name: PROFILE,
    kind: 'docker',
    enabled: true,
    implicit: false,
    allowed_for: { mode: 'everyone', users: [] },
    cross_thread: 'shared',
    acknowledged_at: '2026-12-02T14:30:00.000Z',
    acknowledged_by: null,
    capabilities: {
      isolation: 'vm',
      persistence: 'volume',
      snapshots: false,
      snapshot_kind: null,
      docker_in_thread: null,
      console: null,
      egress: 'open',
      reachability: null,
      guest_transport: null,
      secrets: null,
      image: null,
      max_session_hours: null,
    },
    config: {},
    secret_refs: {},
    backend_identity: 'docker:daemon-5a1e07',
    version: 1,
    updated_at: '2026-12-02T14:30:00.000Z',
    health: 'never_seen',
    last_seen: null,
    running: 0,
    max_running: 3,
    draining_since: null,
    retired_at: null,
    signout_pending: false,
  };
}

/** A runner that stopped after setup: failed, with the controller's code (the phase is still on). */
const stopped = (lima: LimaMock) =>
  lima.state === 'failed' && lima.lastError?.code === 'controller';

/** Keeps the `managed-lima` runner in step with the state: present while starting, running, stopping or stopped. */
export function syncLimaRunner(): void {
  const lima = world();
  const { state } = lima;
  const has = state === 'starting' || state === 'running' || state === 'stopping' || stopped(lima);
  const existing = mockRunners.runners.find((r) => r.name === PROFILE);
  if (!has) {
    if (existing) mockRunners.runners.splice(mockRunners.runners.indexOf(existing), 1);
    return;
  }
  const runner = existing ?? limaRunner();
  if (!existing) mockRunners.runners.push(runner);
  runner.health = state === 'starting' ? 'never_seen' : 'online';
  runner.last_seen = state === 'starting' ? null : '2026-12-02T14:41:00.000Z';
}

const iso = (ms: number) => new Date(ms).toISOString();

function stepsOf(lima: LimaMock): LimaStep[] {
  const now = Date.now();
  return LIMA_STEPS.map((id, index): LimaStep => {
    const began = lima.startedAt ?? now;
    switch (lima.state) {
      case 'setting_up':
        if (index < lima.step) return { id, state: 'done', started_at: iso(began - 60_000) };
        if (index === lima.step) return { id, state: 'running', started_at: iso(began) };
        return { id, state: 'todo' };
      case 'failed':
        if (index < lima.step) return { id, state: 'done', started_at: iso(began - 60_000) };
        if (index === lima.step)
          return { id, state: 'failed', started_at: iso(began), finished_at: iso(now) };
        return { id, state: 'todo' };
      case 'starting':
      case 'running':
      case 'stopping':
        return { id, state: 'done', started_at: iso(now - 600_000) };
      case 'off':
        return { id, state: 'todo' };
    }
  });
}

function statusOf(lima: LimaMock): LimaRunnerStatus {
  const reasons: LimaRefusal[] =
    lima.reason === null ? [] : [{ code: lima.reason, message: REASONS[lima.reason] }];
  return {
    available: lima.reason === null,
    reasons,
    state: lima.state,
    steps: stepsOf(lima),
    last_error: lima.lastError,
    profile: PROFILE,
    vm: VM,
    sizes: lima.sizes,
    image_source: lima.image,
  };
}

/** One read moves time on, unless the scenario is fixed. */
function advance(lima: LimaMock): void {
  if (lima.fixed) return;
  switch (lima.state) {
    case 'setting_up':
      if (lima.step + 1 >= LIMA_STEPS.length) {
        lima.state = 'starting';
      } else {
        lima.step += 1;
        lima.startedAt = Date.now();
      }
      break;
    case 'starting':
      lima.state = 'running';
      break;
    case 'stopping':
      lima.state = 'off';
      break;
    case 'off':
    case 'running':
    case 'failed':
      break;
  }
  syncLimaRunner();
}

function adminOr404(request?: Request): Response | undefined {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? undefined : problem(404, 'not_found');
}

const stepUpRefusal = () =>
  mockState.stepUpRequired
    ? problem(403, 'step_up_required', 'Confirm it is you', {
        detail: 'Sign in again to set up or turn off the Lima VM.',
      })
    : undefined;

const noStore = { 'Cache-Control': 'no-store' };
const answer = (lima: LimaMock, status: 200 | 202) =>
  HttpResponse.json(statusOf(lima), { status, headers: noStore });

const refusal = (reason: string, title: string, detail: string, extra: object = {}) =>
  problem(409, 'conflict', title, { detail, reason, ...extra });

/** The size fields of `:setup` against the ranges of the API: cpus 1 to 64, memory 2 to 256, disk 20 to 2048. */
function sizesOf(body: Record<string, unknown>): LimaSizes | Response {
  const ranges = [
    ['cpus', 1, 64, 'CPUs'],
    ['memory_gib', 2, 256, 'Memory'],
    ['disk_gib', 20, 2048, 'Disk'],
  ] as const;
  const out: LimaSizes = { ...world().sizes };
  for (const [field, low, high, label] of ranges) {
    const value = body[field];
    if (value === undefined || value === null) continue;
    if (typeof value !== 'number' || !Number.isInteger(value) || value < low || value > high) {
      const message = `${label} must be from ${String(low)} to ${String(high)}.`;
      return problem(422, 'validation_failed', 'Invalid request', {
        detail: message,
        errors: [{ pointer: `/${field}`, code: 'out_of_range', message }],
      });
    }
    out[field] = value;
  }
  return out;
}

export const limaRunnerHandlers: HttpHandler[] = [
  // Not an answer: the runner list is read while the runner exists, so the profile is added first.
  http.get('/api/v1/admin/runners', () => {
    syncLimaRunner();
  }),

  http.get('/api/v1/admin/lima-runner', () => {
    const denied = adminOr404();
    if (denied) return denied;
    const lima = world();
    advance(lima);
    return answer(lima, 200);
  }),

  http.post('/api/v1/admin/lima-runner\\:setup', async ({ request }) => {
    const denied = adminOr404(request) ?? stepUpRefusal();
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const lima = world();
    if (body['acknowledge'] !== true)
      return problem(422, 'validation_failed', 'Invalid request', {
        detail: 'Accept the risk first.',
        errors: [{ pointer: '/acknowledge', code: 'required', message: 'Accept the risk first.' }],
      });
    if (lima.reason !== null) {
      const message = REASONS[lima.reason];
      return refusal(lima.reason, 'Lima cannot be set up here', message, {
        reasons: [{ code: lima.reason, message }],
      });
    }
    if (lima.state === 'setting_up' || lima.state === 'stopping')
      return refusal(
        'lima_runner_busy',
        'The Lima VM is busy',
        'A setup or a turn-off is running. Wait for it to finish.',
      );
    if (lima.state === 'starting' || lima.state === 'running' || stopped(lima))
      return refusal(
        'lima_runner_on',
        'The Lima runner is on',
        'Turn the runner off before you set it up again.',
      );
    const sizes = sizesOf(body);
    if (sizes instanceof Response) return sizes;
    Object.assign(lima, {
      state: 'setting_up',
      step: 0,
      startedAt: Date.now(),
      fixed: false,
      sizes,
      lastError: null,
    } satisfies Partial<LimaMock>);
    syncLimaRunner();
    return answer(lima, 202);
  }),

  http.post('/api/v1/admin/lima-runner\\:disable', ({ request }) => {
    const denied = adminOr404(request) ?? stepUpRefusal();
    if (denied) return denied;
    const lima = world();
    if (lima.state === 'setting_up')
      return refusal(
        'lima_runner_busy',
        'The Lima VM is busy',
        'A setup is running. Wait for it to finish.',
      );
    if (lima.state === 'starting' || lima.state === 'running' || stopped(lima)) {
      lima.state = 'stopping';
      lima.lastError = null;
      lima.fixed = false;
      syncLimaRunner();
      return answer(lima, 202);
    }
    return answer(lima, lima.state === 'stopping' ? 202 : 200);
  }),
];
