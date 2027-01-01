import { http, HttpResponse, type HttpHandler } from 'msw';
import type {
  MoveAttempt,
  MoveAwaiting,
  MoveChecks,
  MoveReconnectItem,
  MoveServer,
  MoveLinks,
  MoveStep,
  MoveStepName,
  MoveView,
} from '@/shell/settings/move/api';
import { authenticate, authenticateUnsafe, jsonBody, problem, roleOf } from './http';

/**
 * The move admin API (OV4f, `/api/v1/admin/move`, the contract in the plan's Group E/F) and the
 * target's anonymous status. Admin only. The scenario is the storage key `wrapt.mock.move`:
 *
 * - `connect`: no attempt (the paste-the-setup-link form; also what local mode starts from);
 * - `checks-blocked`: a draft with a person who has no way in and a thread without a decision;
 * - `checks-clear` (also the default after connecting): a draft whose checks all pass; `checks-s3`:
 *   the same, and nobody can see the room in an object store and beside the database;
 * - `moving`: the upload step is running (the page polls); `failed`, `failed-offline` (the server
 *   could not be told to release its copy), `ready` (the links and Switch);
 * - `moved`, `moved-unconfirmed`, `moved-warning`: every `/api` call answers `410 moved` (the old
 *   computer after the switch: confirmed, not confirmed yet, and not confirmed with 4 days left);
 * - `receiving`, `receiving-waiting`, `receiving-keys`, `receiving-ready`: the target's fence;
 * - `banner`: a normal Wrapt whose bootstrap says `moving`.
 *
 * Starting a move from `checks-clear` advances one step on every read.
 *
 * Where Wrapt goes (OV4g): every scenario above without an attempt shows "Where should Wrapt go?"
 * with all server choices on offer.
 *
 * - `where-not-set-up`: the server choices (and the paired machine) are off, with their reason;
 * - `where-server`: this Wrapt runs on a server (the way back and "A server you already set up");
 * - `do-no-account`: no DigitalOcean account is connected yet;
 * - `server-creating`, `server-installing`, `server-dns`, `server-tls`, `server-answering`,
 *   `server-ready`, `server-failed-size`, `server-failed-fresh`, `server-gone`: the server a
 *   create makes (or the one remembered in `wrapt.move.server`, `RESUME_SERVER`) stays in that
 *   state; without such a scenario it moves one state on every read;
 * - `await-waiting`, `await-expired`: the wait for a computer (the way back);
 * - `checks-runners`, `checks-computer`: a draft whose checks show the runners card, or the two
 *   panels of a move to a computer;
 * - `arrived`: this Wrapt received a move: the reconnect list and the runners (one of them is
 *   the machine Wrapt runs on now).
 *
 * A paired machine becomes Wrapt's home (OV4g2): every scenario lists the paired machines except
 * `paired-none`.
 *
 * - `paired-pick`: the machines, a create that moves one install step on every read;
 * - `paired-none`: no paired machine yet (the empty list);
 * - `paired-stepup`: a create answers `403 step_up_required`;
 * - `paired-installing`, `paired-failed`, `paired-ready`: the install the create makes (or the one
 *   remembered in `wrapt.move.server`, `RESUME_SERVER`) stays at "Starting Wrapt", failed at
 *   "Opening port 443", or connected. `:release` of a failed one answers `released`; of a running
 *   one it answers `destroying`, and the next read of the server answers `released`.
 *
 * A create like the server's: an IPv4 home-network host needs `files_host`, a name that differs
 * from the host (`422 move_address_invalid` otherwise).
 *
 * An own server on the home network (ADR-0125 R1) stops at `answering` until `:connect` gets
 * `HOME_FINGERPRINT` (any case, spaces and dashes as the server allows); another fingerprint is
 * `409 fingerprint_mismatch`, and anything but twelve Crockford symbols is
 * `422 move_fingerprint_invalid`.
 */

export const MOCK_MOVE_KEY = 'wrapt.mock.move';
const TARGET = 'https://wrapt.northwind.example';
const MOVED_TO = TARGET;

type Scenario = string;

export function mockMoveScenario(): Scenario {
  try {
    return globalThis.localStorage.getItem(MOCK_MOVE_KEY) ?? 'connect';
  } catch {
    return 'connect';
  }
}

const STEP_ORDER: MoveStepName[] = ['freeze', 'export', 'upload', 'restore', 'verify', 'ready'];

interface Person {
  user_id: string;
  name: string;
  email: string;
  role: 'admin' | 'member' | 'guest';
  current: { kind: string; name?: string }[];
  deactivated: boolean;
  blocked: boolean;
}

interface Thread {
  key: string;
  title: string;
  owner_name: string;
  decision: 'end' | 'leave_suspended' | null;
}

interface MockMove {
  scenario: Scenario;
  attempt: MoveAttempt | null;
  mode: 'normal' | 'moving' | 'moved';
  people: Person[];
  threads: Thread[];
  providers: {
    id: string;
    name: string;
    tested: boolean;
    file_configured: boolean;
    /** Reads of the checks left until the test the person started in another tab passes. */
    testing: number;
  }[];
  linksRefreshed: number;
  auto: boolean;
  server: MockServer | null;
  awaiting: MoveAwaiting | null;
  reconnect: MoveReconnectItem[];
}

interface MockServer {
  id: string;
  name: string;
  provider: MoveServer['provider'];
  host: string;
  kind: MoveServer['address_kind'];
  /** The state a read answers with next; it moves on by one per read unless the scenario fixes it. */
  at: number;
  fixed: string | null;
  destroyed: boolean;
  /** The cloud account it was created with (DigitalOcean only). */
  connection: { scope: string; label: string } | null;
  /** The pairing of a paired machine's server. */
  pairing: string | null;
  /** The files host the person gave (a home-network address has no `files.<host>` to derive). */
  filesHost: string | null;
  /** A paired machine accepted `:release` and removes what it installed; the next read says released. */
  releasing: boolean;
  /** The fingerprint `:connect` matched (an own server on the home network, ADR-0125 R1). */
  fingerprint: string | null;
}

const stepView = (
  step: MoveStepName,
  status: MoveStep['status'],
  detail: string | null,
  progress: MoveStep['progress'] = null,
): MoveStep => ({
  step,
  status,
  started_at: status === 'pending' ? null : '2026-10-20T07:50:00Z',
  finished_at: status === 'done' || status === 'failed' ? '2026-10-20T07:55:00Z' : null,
  detail,
  progress,
});

const DONE_DETAIL: Record<MoveStepName, string> = {
  freeze: 'Changes paused; 3 threads suspended',
  export: '9.6 GB bundled',
  upload: 'Sent.',
  restore: 'The server rebuilt the database and files.',
  verify: 'Every key is readable',
  ready: 'Waiting for you to switch',
};

/** Steps up to `at` done, `at` in `status`, the rest pending. */
export function stepsAt(
  at: MoveStepName | null,
  status: 'running' | 'failed' | 'done' = 'running',
  progress: MoveStep['progress'] = null,
  detail: string | null = null,
): MoveStep[] {
  const index = at === null ? -1 : STEP_ORDER.indexOf(at);
  return STEP_ORDER.map((name, i) => {
    if (at === null) return stepView(name, 'pending', null);
    if (i < index || (i === index && status === 'done'))
      return stepView(name, 'done', DONE_DETAIL[name]);
    if (i === index) return stepView(name, status, detail, progress);
    return stepView(name, 'pending', null);
  });
}

function attemptOf(
  state: MoveAttempt['state'],
  steps: MoveStep[],
  extra: Partial<MoveAttempt> = {},
): MoveAttempt {
  return {
    id: '0198a1c4-0000-7000-8000-000000000001',
    state,
    target: {
      address: `${TARGET}/setup`,
      origin: TARGET,
      release: '1.4.0',
      source_release: '1.4.0',
      via: 'https',
    },
    steps,
    failure: null,
    target_release_pending: false,
    keep_fallback: true,
    links_valid_until: null,
    started_by: { id: '0198a1c4-0000-7000-8000-0000000000aa', name: 'Ada Okafor' },
    started_at: state === 'draft' ? null : '2026-10-20T07:50:00Z',
    ...extra,
  };
}

function seed(scenario: Scenario): MockMove {
  const blocked = scenario === 'checks-blocked';
  const base: MockMove = {
    scenario,
    attempt: null,
    mode: 'normal',
    people: [
      {
        user_id: '0198a1c4-0000-7000-8000-0000000000aa',
        name: 'Ada Okafor',
        email: 'ada@northwind.example',
        role: 'admin',
        current: [{ kind: 'password' }],
        deactivated: false,
        blocked: false,
      },
      {
        user_id: '0198a1c4-0000-7000-8000-0000000000bb',
        name: 'Bruno Lind',
        email: 'bruno@northwind.example',
        role: 'member',
        current: [{ kind: 'passkey' }],
        deactivated: false,
        blocked,
      },
      {
        user_id: '0198a1c4-0000-7000-8000-0000000000cc',
        name: 'Chen Wei',
        email: 'chen@northwind.example',
        role: 'member',
        current: [{ kind: 'google' }],
        deactivated: false,
        blocked: false,
      },
      {
        user_id: '0198a1c4-0000-7000-8000-0000000000dd',
        name: 'Dana Ruiz',
        email: 'dana@northwind.example',
        role: 'guest',
        current: [{ kind: 'provider', name: 'Northwind SSO' }],
        deactivated: false,
        blocked: false,
      },
    ],
    threads: [
      {
        key: 'TH-1',
        title: 'Quality Check: failing tests in PR comment',
        owner_name: 'Chen Wei',
        decision: 'end',
      },
      {
        key: 'TH-2',
        title: 'Northwind pilot: weekly digest draft',
        owner_name: 'Ada Okafor',
        decision: blocked ? null : 'leave_suspended',
      },
    ],
    providers: [
      {
        id: '0198a1c4-0000-7000-8000-0000000000e1',
        name: 'Google',
        tested: true,
        file_configured: false,
        testing: 0,
      },
      {
        id: '0198a1c4-0000-7000-8000-0000000000e2',
        name: 'Northwind SSO',
        tested: !blocked,
        file_configured: false,
        testing: 0,
      },
    ],
    linksRefreshed: 0,
    auto: false,
    server: null,
    awaiting: null,
    reconnect: scenario === 'arrived' ? reconnectItems() : [],
  };
  switch (scenario) {
    case 'await-waiting':
      base.awaiting = { state: 'waiting', expires_at: '2026-10-20T10:15:00Z' };
      break;
    case 'await-expired':
      base.awaiting = { state: 'expired', expires_at: '2026-10-20T09:45:00Z' };
      break;
    case 'checks-runners':
    case 'checks-computer':
    case 'checks-blocked':
    case 'checks-clear':
    case 'checks-s3':
      base.attempt = attemptOf('draft', stepsAt(null));
      break;
    case 'moving':
      base.attempt = attemptOf(
        'uploading',
        stepsAt('upload', 'running', { done: 62, total: 100 }, 'Sending the bundle to the server.'),
      );
      base.mode = 'moving';
      break;
    case 'failed':
    case 'failed-offline':
      base.attempt = attemptOf(
        'failed',
        stepsAt('verify', 'failed', null, 'The server could not read every key.'),
        {
          failure: {
            step: 'verify',
            reason: 'key_unreadable',
            detail:
              'The server could not read the integration credentials with the key they came with (key check: integrations master key).',
          },
          target_release_pending: scenario === 'failed-offline',
        },
      );
      base.mode = 'moving';
      break;
    case 'ready':
    case 'ready-expiring':
      base.attempt = attemptOf('ready', stepsAt('ready', 'done'), {
        links_valid_until: '2026-10-21T14:05:00Z',
      });
      base.mode = 'moving';
      break;
    default:
      break;
  }
  return base;
}

const OLD = 'https://laptop.example:8080';

/** The registrations that still hold the old address after a move (the mockup's `MVS_ITEMS`). */
function reconnectItems(): MoveReconnectItem[] {
  const own = (
    key: string,
    kind: MoveReconnectItem['kind'],
    provider: string,
    name: string,
    holds: string,
    path: string,
    fix: MoveReconnectItem['fix'],
    st: MoveReconnectItem['state'],
    extra: Partial<MoveReconnectItem> = {},
  ): MoveReconnectItem => ({
    key,
    kind,
    provider,
    name,
    holds,
    old_url: `${OLD}${path}`,
    new_url: `${TARGET}${path}`,
    fix,
    state: st,
    ...extra,
  });
  return [
    own(
      'sign_in:google',
      'sign_in',
      'google',
      'Google sign-in',
      'The Google Cloud OAuth client',
      '/auth/callback',
      'test',
      'needs_fix',
    ),
    own(
      'sign_in:northwind-sso',
      'sign_in',
      'northwind-sso',
      'Northwind SSO',
      'The Northwind identity provider',
      '/auth/oidc/northwind/callback',
      'test',
      'done',
    ),
    own(
      'oauth:google',
      'oauth_app',
      'google',
      'Google (Calendar, Meet, Gmail) OAuth app',
      'The Google Cloud OAuth client',
      '/api/v1/integrations/oauth/callback',
      'mark_fixed',
      'needs_fix',
    ),
    own(
      'oauth:digitalocean',
      'oauth_app',
      'digitalocean',
      'DigitalOcean OAuth app',
      'The OAuth app in DigitalOcean',
      '/api/v1/integrations/oauth/callback',
      'settings',
      'not_configured_here',
    ),
    {
      key: 'webhook:github',
      kind: 'webhook',
      provider: 'github',
      name: 'GitHub App webhook',
      holds: 'The webhook address of the GitHub App',
      old_url: '',
      new_url: null,
      webhook_path: '/v1/github/whk_7d2c91e4a0',
      fix: 'mark_fixed',
      state: 'needs_fix',
    },
    {
      key: 'webhook:stripe',
      kind: 'webhook',
      provider: 'stripe',
      name: 'Stripe webhook',
      holds: 'The webhook endpoint in Stripe',
      old_url: '',
      new_url: null,
      webhook_path: '/v1/stripe/whk_41b8e7c6d3',
      fix: 'mark_fixed',
      state: 'needs_fix',
      detail: 'Stripe answered 401 at the new address: the signing secret did not match.',
    },
    {
      key: 'push:google',
      kind: 'push',
      provider: 'google',
      name: 'Google Calendar push',
      holds: 'Notification channels registered with Google',
      old_url: '',
      new_url: `${TARGET}/api/v1/integrations/google/push`,
      fix: 'mark_fixed',
      state: 'automatic',
    },
  ];
}

let state: MockMove | undefined;

function current(): MockMove {
  const scenario = mockMoveScenario();
  if (state === undefined || state.scenario !== scenario) state = seed(scenario);
  return state;
}

/** Starts the next test from the scenario's seed again. */
export function resetMockMove(): void {
  state = undefined;
}

function checksOf(m: MockMove): MoveChecks {
  const people = m.people
    .filter((p) => !p.deactivated)
    .map((p) => {
      const google = p.current.some((c) => c.kind === 'google') && m.providers[0]?.tested === true;
      const sso = p.current.some((c) => c.kind === 'provider') && m.providers[1]?.tested === true;
      const password = p.current.some((c) => c.kind === 'password');
      const wayIn = p.blocked
        ? 'blocked'
        : password || google || sso
          ? 'keeps_working'
          : 'one_time_link';
      const method = password
        ? { kind: 'password' }
        : google
          ? { kind: 'google' }
          : sso
            ? { kind: 'provider', name: 'Northwind SSO' }
            : null;
      return {
        user_id: p.user_id,
        name: p.name,
        email: p.email,
        role: p.role,
        current: p.current,
        way_in: wayIn,
        ...(wayIn === 'keeps_working' && method !== null ? { method } : {}),
      };
    });
  const undecided = m.threads.filter((t) => t.decision === null).length;
  const blocks = people.some((p) => p.way_in === 'blocked');
  const adminOk = people.some((p) => p.role === 'admin' && p.way_in !== 'blocked');
  const keys = [
    ['Privacy pepper', 'privacy.pepper', 'privacy'],
    ['Sign-in provider secrets', 'identity.secret_key', 'sign-in providers'],
    ['Integration credentials', 'integrations.master_key', 'integrations'],
    ['Threads seat credentials', 'threads.master_key', 'seat credentials'],
  ].map(([name, setting, store]) => ({
    name: name ?? '',
    setting: setting ?? '',
    configured: true,
    stores: [{ name: store ?? '', status: 'ok', reason: null }],
  }));
  return {
    target_origin: TARGET,
    ...(m.scenario === 'checks-runners'
      ? {
          runners: {
            follow: false,
            reason: 'target_does_not_accept_runners',
            runners: [
              { name: 'build-box-1', direction: 'runner_dials' },
              { name: 'mac-mini-studio', direction: 'wrapt_dials' },
            ],
          },
        }
      : {}),
    ...(m.scenario === 'checks-computer'
      ? {
          to_computer: {
            plugins_need_public_address: [
              { plugin: 'revenue', name: 'Revenue' },
              { plugin: 'web-analytics', name: 'Web Analytics' },
              { plugin: 'ab-tests', name: 'A/B Tests' },
              { plugin: 'github', name: 'GitHub' },
            ],
            runners_cannot_follow: [{ name: 'build-box-1', reason: 'needs_relay' }],
          },
        }
      : {}),
    passes: !blocks && adminOk && undecided === 0,
    sign_in: {
      blocks: blocks || !adminOk,
      admin_has_way_in: adminOk,
      password_on_after_move: false,
      people,
      providers: m.providers.map((p) => ({
        id: p.id,
        name: p.name,
        file_configured: p.file_configured,
        tested: p.tested,
        testable: true,
      })),
    },
    worktree: {
      passes: undecided === 0,
      undecided,
      threads: m.threads.map((t) => ({
        key: t.key,
        title: t.title,
        owner_name: t.owner_name,
        status: 'running',
        decision: t.decision,
      })),
    },
    keys: { passes: true, items: keys },
    estimate: {
      database_bytes: 1_200_000_000,
      buckets: [{ name: 'files', objects: 4210, bytes: 8_400_000_000 }],
      plugin_store_bytes: 0,
      total_bytes: 9_600_000_000,
      downtime_minutes: 9,
      space_unknown: m.scenario === 'checks-s3',
      database_space_unknown: m.scenario === 'checks-s3',
    },
    pauses: {
      open_threads: 3,
      running_threads: 3,
      active_loops: 2,
      queued_jobs: [{ queue: 'mail', count: 14 }],
      connected_people: 4,
    },
    does_not_move: [
      {
        kind: 'clickhouse',
        detail:
          'Analytics data in ClickHouse is not moved. Point the new server at the same ClickHouse, or move it yourself.',
      },
      {
        kind: 'file_settings',
        detail:
          'Settings that come from the configuration file, such as the mail transport, stay on each server. The new server uses its own.',
      },
      { kind: 'browser_sessions', detail: 'Everyone signs in again at the new address.' },
    ],
  };
}

function linksOf(m: MockMove): MoveLinks {
  const waiting = m.people.filter(
    (p) => !p.deactivated && p.current.some((c) => c.kind === 'passkey'),
  );
  return {
    links: waiting.map((p) => ({
      user: { id: p.user_id, name: p.name, email: p.email },
      url: `${TARGET}/auth/password/reset#token=wpr_example_${String(m.linksRefreshed)}_${p.name.split(' ')[0]?.toLowerCase() ?? 'x'}`,
      valid_until: m.linksRefreshed > 0 ? '2026-10-22T14:05:00Z' : '2026-10-21T14:05:00Z',
    })),
  };
}

function viewOf(m: MockMove, advance = false): MoveView {
  if (advance && m.auto && m.attempt !== null) {
    // The demo run: one step further on every read, up to ready.
    const order: MoveAttempt['state'][] = [
      'freezing',
      'exporting',
      'uploading',
      'restoring',
      'ready',
    ];
    const at = order.indexOf(m.attempt.state);
    if (at >= 0 && at < order.length - 1) {
      const next = order[at + 1] ?? 'ready';
      const stepFor: Record<string, MoveStepName> = {
        exporting: 'export',
        uploading: 'upload',
        restoring: 'restore',
        ready: 'ready',
      };
      const stepName = stepFor[next] ?? 'ready';
      m.attempt = {
        ...m.attempt,
        state: next,
        steps: stepsAt(
          stepName,
          next === 'ready' ? 'done' : 'running',
          next === 'uploading' ? { done: 40, total: 100 } : null,
        ),
        links_valid_until: next === 'ready' ? '2026-10-21T14:05:00Z' : null,
      };
      if (next === 'ready') m.auto = false;
    }
  }
  return {
    mode: m.mode,
    attempt: m.attempt,
    awaiting: m.awaiting,
    moved:
      m.mode === 'moved'
        ? {
            moved_to: MOVED_TO,
            cutover_at: '2026-10-20T08:10:00Z',
            fallback_delete_at: '2026-11-19T08:10:00Z',
            commit_acked: true,
          }
        : null,
  };
}

const noStore = { 'Cache-Control': 'no-store' };

function admin(request?: Request): Response | undefined {
  const auth = request ? authenticateUnsafe(request) : authenticate();
  if (auth instanceof Response) return auth;
  return roleOf(auth) === 'admin' ? undefined : problem(403, 'forbidden');
}

function wrongState(): Response {
  return problem(409, 'conflict', 'conflict', { reason: 'wrong_state' });
}

/** `moved` and `receiving` answer the bootstrap and the sign-in options themselves. */
function refusal(): Response | undefined {
  const scenario = mockMoveScenario();
  if (scenario.startsWith('moved') || current().mode === 'moved') {
    // `moved` is confirmed; `moved-unconfirmed` waits for the new server; `moved-warning` is day 27.
    const warning = scenario === 'moved-warning';
    return problem(410, 'moved', 'This Wrapt has moved', {
      moved_to: MOVED_TO,
      fallback_delete_at: warning ? '2026-10-24T08:10:00Z' : '2026-11-19T08:10:00Z',
      commit_acked: !(scenario === 'moved-unconfirmed' || warning),
    });
  }
  if (scenario.startsWith('receiving'))
    return problem(503, 'service_unavailable', 'Receiving a move', { reason: 'receiving' });
  return undefined;
}

/** The `move` block of the bootstrap: `moving` from the freeze until the move ends. */
export function mockMoveBlock(): { state: 'normal' | 'moving' | 'moved'; moved_to?: string } {
  const scenario = mockMoveScenario();
  if (scenario === 'banner') return { state: 'moving' };
  const m = current();
  return m.mode === 'moving' ? { state: 'moving' } : { state: 'normal' };
}

const RECEIVING: Record<string, string> = {
  receiving: 'restoring',
  'receiving-waiting': 'receiving',
  'receiving-keys': 'verifying',
  'receiving-ready': 'ready',
};

/** Before every other handler: the refusals of a moved or a receiving Wrapt. */
export const moveRefusalHandlers: HttpHandler[] = [
  http.get('/api/v1/bootstrap', () => refusal()),
  http.get('/auth/options', () => refusal()),
  http.get('/api/move/v1/status', () =>
    HttpResponse.json({ state: RECEIVING[mockMoveScenario()] ?? null }, { headers: noStore }),
  ),
];

const BASE = '/api/v1/admin/move';

export const moveHandlers: HttpHandler[] = [
  http.get(BASE, () => {
    const denied = admin();
    if (denied) return denied;
    return HttpResponse.json(viewOf(current(), true), { headers: noStore });
  }),
  http.get(`${BASE}/checks`, () => {
    const denied = admin();
    if (denied) return denied;
    const m = current();
    for (const p of m.providers) {
      if (p.testing > 0 && --p.testing === 0) p.tested = true;
    }
    return m.attempt?.state === 'draft'
      ? HttpResponse.json(checksOf(m), { headers: noStore })
      : wrongState();
  }),
  http.post(`${BASE}/target\\:connect`, async ({ request }) => {
    const denied = admin(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const m = current();
    if (m.attempt !== null && m.attempt.state !== 'cancelled')
      return problem(409, 'conflict', 'conflict', { reason: 'attempt_exists' });
    const link = typeof body.setup_link === 'string' ? body.setup_link : '';
    if (!/^https?:\/\//.test(link)) return problem(422, 'validation', 'Not a setup link');
    for (const reason of [
      'target_not_fresh',
      'target_older',
      'source_older',
      'target_unreachable',
      'bad_mac',
      'bad_proof',
    ]) {
      if (link.includes(reason)) return problem(409, 'conflict', 'conflict', { reason });
    }
    m.attempt = attemptOf('draft', stepsAt(null));
    return HttpResponse.json(viewOf(m));
  }),
  http.post(`${BASE}/target\\:release`, ({ request }) => {
    const denied = admin(request);
    if (denied) return denied;
    const m = current();
    if (m.attempt?.state !== 'draft') return wrongState();
    m.attempt = null;
    return HttpResponse.json(viewOf(m));
  }),
  http.post(`${BASE}/providers/:id\\:test`, ({ request, params }) => {
    const denied = admin(request);
    if (denied) return denied;
    const m = current();
    const provider = m.providers.find((p) => p.id === params.id);
    if (!provider) return problem(404, 'not_found');
    // The test finishes in the other tab: it counts as passed from the second read of the checks.
    provider.testing = 2;
    return HttpResponse.json({
      authorize_url: `https://sso.northwind.example/authorize?state=mock-${provider.name}`,
      redirect_uri: `${TARGET}/auth/callback`,
      finishes_on: 'target',
    });
  }),
  http.post(`${BASE}/threads/:key\\:decide`, async ({ request, params }) => {
    const denied = admin(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const thread = current().threads.find((t) => t.key === params.key);
    if (!thread) return problem(404, 'not_found');
    if (body.decision !== 'end' && body.decision !== 'leave_suspended')
      return problem(422, 'validation');
    thread.decision = body.decision;
    return HttpResponse.json({ key: thread.key, decision: body.decision });
  }),
  http.post(`${BASE}/people/:id\\:deactivate`, ({ request, params }) => {
    const denied = admin(request);
    if (denied) return denied;
    const person = current().people.find((p) => p.user_id === params.id);
    if (!person) return problem(404, 'not_found');
    person.deactivated = true;
    return HttpResponse.json({ user_id: person.user_id, status: 'deactivated' });
  }),
  http.post(`${BASE}\\:start`, ({ request }) => {
    const denied = admin(request);
    if (denied) return denied;
    const m = current();
    if (m.attempt?.state !== 'draft') return wrongState();
    if (!checksOf(m).passes)
      return problem(409, 'conflict', 'conflict', { reason: 'checks_failed' });
    m.attempt = attemptOf('freezing', stepsAt('freeze'));
    m.mode = 'moving';
    m.auto = true;
    return HttpResponse.json(viewOf(m));
  }),
  http.post(`${BASE}\\:retry`, ({ request }) => {
    const denied = admin(request);
    if (denied) return denied;
    const m = current();
    if (m.attempt?.state !== 'failed') return wrongState();
    m.attempt = attemptOf('exporting', stepsAt('export', 'running', { done: 12, total: 96 }));
    return HttpResponse.json(viewOf(m));
  }),
  http.post(`${BASE}\\:cancel`, ({ request }) => {
    const denied = admin(request);
    if (denied) return denied;
    const m = current();
    if (m.attempt === null) return wrongState();
    m.attempt = { ...m.attempt, state: 'cancelled' };
    m.mode = 'normal';
    m.auto = false;
    return HttpResponse.json(viewOf(m));
  }),
  http.get(`${BASE}/links`, () => {
    const denied = admin();
    if (denied) return denied;
    const m = current();
    return m.attempt?.state === 'ready'
      ? HttpResponse.json(linksOf(m), { headers: noStore })
      : wrongState();
  }),
  http.post(`${BASE}/links\\:refresh`, ({ request }) => {
    const denied = admin(request);
    if (denied) return denied;
    const m = current();
    if (m.attempt?.state !== 'ready') return wrongState();
    m.linksRefreshed += 1;
    return HttpResponse.json(linksOf(m), { headers: noStore });
  }),
  http.post(`${BASE}\\:switch`, async ({ request }) => {
    const denied = admin(request);
    if (denied) return denied;
    const body = await jsonBody(request);
    if (body instanceof Response) return body;
    const m = current();
    if (m.attempt?.state !== 'ready') return wrongState();
    if (m.scenario === 'ready-expiring')
      return problem(409, 'conflict', 'conflict', { reason: 'links_expiring' });
    m.attempt = { ...m.attempt, state: 'moved', keep_fallback: body.keep_fallback === true };
    m.mode = 'moved';
    return HttpResponse.json(viewOf(m));
  }),

  ...serverHandlers(),
];

/** The server `wrapt.move.server` may name in the `server-*` scenarios. */
export const RESUME_SERVER = '0198a1c4-0000-7000-8000-0000000000f1';

const IP = '203.0.113.10';
/** What the mock own server on the home network printed (fictional). */
export const HOME_FINGERPRINT = 'K7QF-2M9X-HD4P';

/** Like the server's `Fingerprint::parse`: case, spaces and dashes ignored, O as 0, I and L as 1. */
function fingerprintOf(typed: string): string | null {
  const symbols = typed
    .toUpperCase()
    .replace(/[\s-]/g, '')
    .replace(/O/g, '0')
    .replace(/[IL]/g, '1');
  if (!/^[0-9A-HJKMNP-TV-Z]{12}$/.test(symbols)) return null;
  return `${symbols.slice(0, 4)}-${symbols.slice(4, 8)}-${symbols.slice(8)}`;
}
const DO_ORDER = [
  'requested',
  'creating',
  'installing',
  'waiting_dns',
  'waiting_tls',
  'answering',
  'connected',
] as const;
const FIXED: Readonly<Partial<Record<string, string>>> = {
  'server-creating': 'creating',
  'server-installing': 'installing',
  'server-dns': 'waiting_dns',
  'server-tls': 'waiting_tls',
  'server-answering': 'answering',
  'server-ready': 'connected',
  'server-failed-size': 'failed-size',
  'server-failed-fresh': 'failed-fresh',
  'server-gone': 'gone',
  'paired-installing': 'paired-starting',
  'paired-failed': 'paired-failed',
  'paired-ready': 'connected',
};

/** What a paired machine's server answers, one read after another (state and `install_step`). */
const PAIRED_ORDER: readonly (readonly [string, string])[] = [
  ['requested', 'queued'],
  ['installing', 'checking'],
  ['installing', 'pulling'],
  ['installing', 'starting'],
  ['installing', 'opening_port'],
  ['waiting_tls', 'ready'],
  ['answering', 'ready'],
  ['connected', 'ready'],
];
const PAIRED_PORT_BUSY = 'Something already uses port 443 on this machine.';

const FINGERPRINT = 'SHA256:q3V9mXc2Lr0bYt7KfWn4Hs8EpZ1uJd6AaGi5Oo0TxkM';
const pairingId = (n: number): string => `0198a1c4-0000-7000-8000-0000000001${String(n)}0`;
const linkOf = (state: 'connected' | 'waiting') => ({
  direction: 'wrapt_dials',
  state,
  changed_at: '2026-10-20T08:00:00Z',
});

/** The paired machines of the mockup's `MVS_PM` (fictional hosts). */
const PAIRED_MACHINES = [
  {
    pairing: pairingId(1),
    runner: 'studio-mini',
    hostname: 'studio-mini.lan.example',
    fingerprint: FINGERPRINT,
    address: '192.0.2.10:7443',
    link: linkOf('connected'),
    available: true,
    os: 'linux',
  },
  {
    // Dials Wrapt itself: no address, so the person types the name on the home network.
    pairing: pairingId(2),
    runner: 'garage-nuc',
    hostname: 'garage-nuc.lan.example',
    fingerprint: 'SHA256:Zk4pQ9vTn2Wc7LbXr1HfYe8DsJu3MaGo6NiV0tBq5xE',
    link: { ...linkOf('connected'), direction: 'runner_dials' },
    available: true,
    os: 'linux',
  },
  {
    pairing: pairingId(3),
    runner: 'edge-arm',
    hostname: 'edge-arm.lan.example',
    fingerprint: 'SHA256:Ls1uWd5Xk8Pq3RvTy7Hn2BcMe9JaGo4ZiF6tNb0xQkA',
    link: linkOf('connected'),
    available: false,
    reason: 'update_runner',
  },
  {
    pairing: pairingId(4),
    runner: 'mac-lima',
    hostname: 'mac-lima.lan.example',
    fingerprint: 'SHA256:Rc6vHy2Tn9Wd4LkXq8PbEs1JuMaGo3ZiF5tNb7xQ0kA',
    link: linkOf('connected'),
    available: false,
    reason: 'kind',
  },
  {
    pairing: pairingId(5),
    runner: 'old-box',
    hostname: 'old-box.lan.example',
    fingerprint: 'SHA256:Mx3kBt8Yv1Qd6PnWr5LcHe2JuSaGo9ZiF4tNb7xA0kq',
    link: linkOf('waiting'),
    available: false,
    reason: 'image_store',
  },
  {
    pairing: pairingId(6),
    runner: 'busy-host',
    hostname: 'busy-host.lan.example',
    fingerprint: 'SHA256:Wn7dPq2Ys5Kb9LvTr3HcXe1JuMaGo6ZiF8tNb4xQ0kA',
    link: linkOf('connected'),
    available: false,
    reason: 'ports_busy',
  },
  {
    pairing: pairingId(7),
    runner: 'aws-runner',
    hostname: 'ip-198-51-100-7.compute.example',
    fingerprint: 'SHA256:Tb9eHv4Nk1Yd7PqWr2LcXs5JuMaGo8ZiF3tNb6xQ0kA',
    link: linkOf('connected'),
    available: false,
    reason: 'cloud_aws',
  },
];

const runsOnServer = (scenario: Scenario): boolean =>
  ['where-server', 'await-waiting', 'await-expired', 'checks-computer'].includes(scenario);

function newServer(
  m: MockMove,
  id: string,
  name: string,
  provider: MoveServer['provider'],
  host: string,
  kind: MoveServer['address_kind'],
  connectionId: unknown = DO_ORG,
  pairing: string | null = null,
  filesHost: string | null = null,
): MockServer {
  const account = DO_CONNECTIONS.find((c) => c.id === connectionId) ?? DO_CONNECTIONS[0];
  return {
    id,
    name,
    provider,
    host,
    kind,
    at: 0,
    fixed: FIXED[m.scenario] ?? null,
    destroyed: false,
    connection: provider === 'digitalocean' ? { scope: account.scope, label: account.label } : null,
    pairing,
    filesHost,
    releasing: false,
    fingerprint: null,
  };
}

function pairedState(s: MockServer): readonly [string, string] {
  if (s.fixed === 'paired-starting') return ['installing', 'starting'];
  if (s.fixed === 'paired-failed') return ['failed', 'opening_port'];
  if (s.fixed === 'connected') return ['connected', 'ready'];
  return PAIRED_ORDER[Math.min(s.at, PAIRED_ORDER.length - 1)] ?? ['connected', 'ready'];
}

function serverView(s: MockServer): MoveServer {
  const paired = s.provider === 'paired' ? pairedState(s) : null;
  let stateName: string = s.destroyed
    ? 'destroyed'
    : paired !== null
      ? paired[0]
      : s.fixed === 'failed-size' || s.fixed === 'failed-fresh'
        ? 'failed'
        : (s.fixed ?? DO_ORDER[Math.min(s.at, DO_ORDER.length - 1)] ?? 'connected');
  const withIp = s.fixed !== 'failed-size';
  // An own server on the home network is connected only through `:connect`.
  const home = s.provider === 'own' && s.kind === 'home_network';
  if (home && s.fingerprint === null && stateName === 'connected') stateName = 'answering';
  const failed = stateName === 'failed' || stateName === 'gone';
  const waiting = ['waiting_dns', 'answering', 'requested'].includes(stateName);
  return {
    id: s.id,
    name: s.name,
    provider: s.provider,
    state: stateName,
    address: `https://${s.host}`,
    files_address: `https://${s.filesHost ?? `files.${s.host}`}`,
    address_kind: s.kind,
    created_at: '2026-10-20T09:50:00Z',
    updated_at: '2026-10-20T09:55:00Z',
    ...(s.provider === 'digitalocean' ? { region: 'nyc3', size: 's-2vcpu-4gb' } : {}),
    ...(s.connection === null ? {} : { connection: s.connection }),
    ...(s.fingerprint === null ? {} : { fingerprint: s.fingerprint }),
    ...(paired === null ? {} : { pairing: s.pairing, install_step: paired[1] }),
    ...(withIp && s.provider === 'digitalocean' ? { public_ipv4: IP } : {}),
    ...(withIp
      ? {
          dns: {
            names: [s.host, s.filesHost ?? `files.${s.host}`],
            points_to: s.provider === 'digitalocean' ? IP : null,
          },
        }
      : {}),
    ...(failed
      ? {
          error:
            s.fixed === 'failed-size'
              ? 'DigitalOcean does not offer this size in this region.'
              : s.fixed === 'failed-fresh'
                ? 'This server is not new: it already has people or data.'
                : paired !== null
                  ? PAIRED_PORT_BUSY
                  : 'The server was deleted at DigitalOcean.',
        }
      : {}),
    ...(waiting && stateName === 'waiting_dns'
      ? {
          waiting_for: `${s.host} points to 198.51.100.7; files.${s.host} points to 198.51.100.7; both should point to ${IP}`,
        }
      : {}),
  };
}

function serverHandlers(): HttpHandler[] {
  const adminOnly = (request?: Request): Response | undefined => admin(request);
  return [
    http.get(`${BASE}/targets`, () => {
      const denied = adminOnly();
      if (denied) return denied;
      const m = current();
      const onServer = runsOnServer(m.scenario);
      const notSet = m.scenario === 'where-not-set-up';
      const server = (
        choice: 'digitalocean' | 'aws' | 'kubernetes' | 'own_server' | 'paired_machine',
      ) => ({
        choice,
        ...(onServer
          ? {
              available: false,
              code: 'runs_here',
              reason: 'This Wrapt already runs on a server. Move it to a computer instead.',
            }
          : notSet
            ? {
                available: false,
                code: 'not_set_up',
                reason:
                  'Not set up on this server: the operator still has to say where the Wrapt server files come from.',
              }
            : { available: true }),
      });
      return HttpResponse.json(
        {
          runs_on_server: onServer,
          choices: [
            server('digitalocean'),
            server('aws'),
            server('kubernetes'),
            server('own_server'),
            { choice: 'existing', available: true },
            server('paired_machine'),
            onServer
              ? { choice: 'computer', available: true }
              : {
                  choice: 'computer',
                  available: false,
                  code: 'runs_here',
                  reason: 'Only a Wrapt that runs on a server can move back to a computer.',
                },
          ],
          digitalocean:
            m.scenario === 'do-no-account' ? { connections: [] } : { connections: DO_CONNECTIONS },
        },
        { headers: noStore },
      );
    }),
    http.get(`${BASE}/paired-machines`, () => {
      const denied = adminOnly();
      if (denied) return denied;
      return HttpResponse.json(current().scenario === 'paired-none' ? [] : PAIRED_MACHINES, {
        headers: noStore,
      });
    }),
    http.get(`${BASE}/servers/digitalocean/choices`, () => {
      const denied = adminOnly();
      if (denied) return denied;
      return HttpResponse.json(
        {
          estimate_bytes: 9_600_000_000,
          regions: [
            { slug: 'nyc3', name: 'New York 3' },
            { slug: 'sfo3', name: 'San Francisco 3' },
            { slug: 'ams3', name: 'Amsterdam 3' },
            { slug: 'fra1', name: 'Frankfurt 1' },
          ],
          sizes: [
            ['s-2vcpu-4gb', 2, 4, 80, 24, 0.036, true],
            ['s-4vcpu-8gb', 4, 8, 160, 48, 0.071, false],
            ['s-8vcpu-16gb', 8, 16, 320, 96, 0.143, false],
          ].map(([slug, vcpus, gb, disk, monthly, hourly, recommended]) => ({
            slug,
            vcpus,
            memory_mb: Number(gb) * 1024,
            disk_gb: disk,
            price_monthly: monthly,
            price_hourly: hourly,
            recommended,
            regions: ['nyc3', 'sfo3', 'ams3', 'fra1'],
          })),
        },
        { headers: noStore },
      );
    }),
    http.post(`${BASE}/servers`, async ({ request }) => {
      const denied = adminOnly(request);
      if (denied) return denied;
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const m = current();
      if (m.scenario === 'where-not-set-up')
        return problem(503, 'service_unavailable', 'Not set up', {
          reason: 'move_server_unavailable',
        });
      if (body.provider === 'paired') {
        if (m.scenario === 'paired-stepup') return problem(403, 'step_up_required');
        const known = PAIRED_MACHINES.find((p) => p.pairing === body.pairing);
        if (known === undefined || known.fingerprint !== body.fingerprint)
          return problem(409, 'conflict', 'conflict', { reason: 'move_paired_fingerprint' });
        if (!known.available)
          return problem(409, 'conflict', 'conflict', {
            reason: 'move_paired_unavailable',
            detail: 'This machine cannot be Wrapt’s home now.',
          });
      }
      const address = (body.address ?? {}) as { kind?: string; host?: string; files_host?: string };
      const host = typeof address.host === 'string' ? address.host : '';
      if (host === '' || host.includes('invalid'))
        return problem(422, 'validation', 'Invalid address', { reason: 'move_address_invalid' });
      // Like the server: an address needs a second name for the files (`address_of`).
      const filesHost = typeof address.files_host === 'string' ? address.files_host : null;
      if (
        /^\d{1,3}(\.\d{1,3}){3}$/.test(host) &&
        (filesHost === null || /^\d{1,3}(\.\d{1,3}){3}$/.test(filesHost) || filesHost === host)
      )
        return problem(422, 'validation', 'Invalid address', {
          reason: 'move_address_invalid',
          detail: 'Give a name for the files address too, such as files.wrapt.lan.',
          errors: [
            {
              code: 'required',
              message: 'Give a name for the files address too.',
              pointer: '/address/files_host',
            },
          ],
        });
      const pairing = typeof body.pairing === 'string' ? body.pairing : null;
      const name =
        typeof body.name === 'string'
          ? body.name
          : (PAIRED_MACHINES.find((p) => p.pairing === pairing)?.runner ?? 'wrapt-home');
      if (name === 'taken')
        return problem(409, 'conflict', 'conflict', { reason: 'move_server_name_taken' });
      const provider = body.provider as MoveServer['provider'];
      const id = '0198a1c4-0000-7000-8000-0000000000f2';
      m.server = newServer(
        m,
        id,
        name,
        provider,
        host,
        address.kind === 'home_network' ? 'home_network' : 'domain',
        body.connection,
        pairing,
        filesHost,
      );
      const view = serverView(m.server);
      const created: Record<string, unknown> = { ...view };
      if (provider === 'aws')
        created.aws_link =
          'https://eu-west-1.console.aws.example/cloudformation/home#/stacks/quickCreateStack?stackName=wrapt-home';
      if (provider === 'kubernetes') {
        // Like the server: My own PostgreSQL names the secret the chart reads.
        const external =
          body.database === 'external'
            ? ' \\\n  --set database.mode=external --set database.existingSecret=wrapt-database'
            : '';
        created.helm = `helm install wrapt https://get.wrapt.example/wrapt-chart.tgz \\\n  --namespace wrapt --create-namespace \\\n  --set address=https://${host} \\\n  --set-file setupTokenSha256=setup-token.sha256${external}`;
        created.setup_file = `${BASE}/servers/${id}/setup-file`;
      }
      if (provider === 'own')
        created.install_command = `curl -fsSL https://get.wrapt.example/install-server.sh | sudo sh -s -- --url https://${host} --setup-token-sha256 3f9a…${address.kind === 'home_network' ? ' --home-network' : ''}`;
      return HttpResponse.json(created, { status: 201, headers: noStore });
    }),
    http.get(`${BASE}/servers/:id`, ({ params }) => {
      const denied = adminOnly();
      if (denied) return denied;
      const m = current();
      if (m.server === null && params.id === RESUME_SERVER && FIXED[m.scenario] !== undefined)
        m.server = m.scenario.startsWith('paired-')
          ? newServer(
              m,
              RESUME_SERVER,
              'studio-mini',
              'paired',
              'wrapt.example.com',
              'domain',
              undefined,
              pairingId(1),
            )
          : newServer(
              m,
              RESUME_SERVER,
              'wrapt-home',
              'digitalocean',
              'wrapt.northwind.example',
              'domain',
            );
      const s = m.server;
      if (s === null || s.id !== params.id) return problem(404, 'not_found');
      // The machine finished removing what was installed: the row is released.
      if (s.releasing) {
        s.releasing = false;
        s.destroyed = true;
        return HttpResponse.json({ ...serverView(s), state: 'released' }, { headers: noStore });
      }
      const view = serverView(s);
      s.at += 1;
      return HttpResponse.json(view, { headers: noStore });
    }),
    http.get(`${BASE}/servers/:id/setup-file`, () => {
      const denied = adminOnly();
      if (denied) return denied;
      return new HttpResponse(
        '3f9a0c52d1e84b7a96f0c3d5e2a81b4c7d9e6f5a4b3c2d1e0f9a8b7c6d5e4f3a\n',
        {
          headers: { 'Content-Type': 'text/plain', ...noStore },
        },
      );
    }),
    http.post(`${BASE}/servers/:id\\:destroy`, ({ request }) => {
      const denied = adminOnly(request);
      if (denied) return denied;
      const s = current().server;
      if (s === null) return problem(404, 'not_found');
      s.destroyed = true;
      return HttpResponse.json(serverView(s));
    }),
    http.post(`${BASE}/servers/:id\\:connect`, async ({ request }) => {
      const denied = adminOnly(request);
      if (denied) return denied;
      const s = current().server;
      if (s === null) return problem(404, 'not_found');
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      const typed = fingerprintOf(typeof body.fingerprint === 'string' ? body.fingerprint : '');
      if (typed === null)
        return problem(422, 'validation', 'Not a fingerprint', {
          reason: 'move_fingerprint_invalid',
        });
      if (s.provider !== 'own' || s.kind !== 'home_network' || serverView(s).state !== 'answering')
        return problem(409, 'conflict', 'conflict', { reason: 'move_server_state' });
      if (typed !== HOME_FINGERPRINT)
        return problem(409, 'conflict', 'conflict', { reason: 'fingerprint_mismatch' });
      s.fingerprint = typed;
      s.fixed = 'connected';
      return HttpResponse.json(serverView(s));
    }),
    http.post(`${BASE}/servers/:id\\:release`, ({ request }) => {
      const denied = adminOnly(request);
      if (denied) return denied;
      const s = current().server;
      if (s === null) return problem(404, 'not_found');
      // A paired install that is not failed: the machine takes a few seconds to remove it.
      if (s.provider === 'paired' && !s.destroyed && pairedState(s)[0] !== 'failed') {
        s.releasing = true;
        return HttpResponse.json({ ...serverView(s), state: 'destroying' });
      }
      s.destroyed = true;
      return HttpResponse.json({ ...serverView(s), state: 'released' });
    }),
    http.get(`${BASE}/target\\:await`, () => {
      const denied = adminOnly();
      if (denied) return denied;
      const m = current();
      return m.awaiting === null
        ? problem(404, 'not_found')
        : HttpResponse.json(m.awaiting, { headers: noStore });
    }),
    http.post(`${BASE}/target\\:await`, async ({ request }) => {
      const denied = adminOnly(request);
      if (denied) return denied;
      const body = await jsonBody(request);
      if (body instanceof Response) return body;
      if (typeof body.code !== 'string' || !body.code.startsWith('wsetup_'))
        return problem(422, 'validation', 'Not a code');
      const m = current();
      m.awaiting = { state: 'waiting', expires_at: '2026-10-20T10:15:00Z' };
      return HttpResponse.json(m.awaiting);
    }),
    http.get(`${BASE}/reconnect`, () => {
      const denied = adminOnly();
      if (denied) return denied;
      const m = current();
      const items = m.reconnect;
      return HttpResponse.json(
        {
          items,
          moved_from: items.length === 0 ? null : OLD,
          moved_at: items.length === 0 ? null : '2026-12-05T09:30:00Z',
          runners:
            items.length === 0
              ? []
              : [
                  {
                    name: 'build-box-1',
                    direction: 'runner_dials',
                    state: 'connected',
                    this_machine: false,
                  },
                  {
                    name: 'studio-mini',
                    direction: 'wrapt_dials',
                    state: 'connected',
                    this_machine: true,
                  },
                  {
                    name: 'mac-mini-studio',
                    direction: 'wrapt_dials',
                    state: 'waiting',
                    this_machine: false,
                  },
                  {
                    name: 'office-nuc',
                    direction: 'runner_dials',
                    state: 'connected',
                    this_machine: false,
                  },
                  {
                    name: 'lab-pc',
                    direction: 'wrapt_dials',
                    state: 'unreachable',
                    this_machine: false,
                  },
                ],
        },
        { headers: noStore },
      );
    }),
    http.post(`${BASE}/reconnect/:item\\:done`, ({ request, params }) => {
      const denied = adminOnly(request);
      if (denied) return denied;
      const key = decodeURIComponent(String(params.item));
      const item = current().reconnect.find((i) => i.key === key);
      if (!item) return problem(404, 'not_found');
      item.state = 'done';
      return HttpResponse.json(item);
    }),
    http.post(`${BASE}/reconnect/:item\\:test`, ({ request, params }) => {
      const denied = adminOnly(request);
      if (denied) return denied;
      const key = decodeURIComponent(String(params.item));
      const item = current().reconnect.find((i) => i.key === key);
      if (!item) return problem(404, 'not_found');
      return HttpResponse.json({
        authorize_url: `https://accounts.example/o/oauth2/auth?state=mock-${item.provider}`,
      });
    }),
  ];
}

const DO_ORG = '0198a1c4-0000-7000-8000-0000000000d1';
const DO_ME = '0198a1c4-0000-7000-8000-0000000000d2';

/** The DigitalOcean accounts the mock has: the company's, then Ada's own. */
const DO_CONNECTIONS = [
  { id: DO_ORG, label: 'Northwind (ops@northwind.example)', scope: 'org', state: 'active' },
  { id: DO_ME, label: 'ada.okafor@northwind.example', scope: 'user', state: 'active' },
] as const;
