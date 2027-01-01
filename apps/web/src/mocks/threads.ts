import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import type {
  AddContext,
  AddMember,
  AddPrLink,
  AgentOption,
  ApprovalView,
  CapacityPreview,
  CreateBucket,
  CreateSkill,
  CreateThread,
  EntityChip,
  FinishThread,
  ModelOption,
  PoolBucket,
  PoolSummary,
  PooledAcceptance,
  ResolveApproval,
  RunnerOption,
  SandboxSize,
  SendMessage,
  SetCredential,
  StepView,
  SwitchDriver,
  Thread,
  ThreadAgent,
  ThreadEventV1,
  ThreadOptions,
  ConsolePreview,
  ConsolePreviewList,
  ConsoleTicketResponse,
  EventsPage,
  MessagePosted,
  ThreadCounts,
  ThreadPage,
  ThreadPatch,
  ThreadPill,
  ThreadStatus,
  SubagentView,
  ThreadSummary,
  UpdateBucket,
  UpdateSkill,
  ImportSkill,
  SkillFile,
} from '@wrapt/api-client/platform';
import type { ProblemDocument } from '@wrapt/api-client/query';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import { findMockUser, MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  expectedVersion,
  idempotencyStore,
  listParams,
  problem,
  roleOf,
  type Authed,
} from './http';
import { isMockIsolationOn, mockProjectAdmins, mockProjectRepos } from './projects';
import { appendStream, emitChunk, commitChange, seedStream } from './realtime';
import {
  approvalsOf,
  CREDENTIAL_OF,
  createdAt,
  FIXTURE_BLOBS,
  FIXTURE_BUCKETS,
  FIXTURE_PROJECTS,
  FIXTURE_LOCAL_MODELS,
  FIXTURE_MODEL_OPTIONS,
  FIXTURE_OPENCODE_SNAPSHOTS,
  FIXTURE_MODEL_VERSIONS,
  FIXTURE_MODELS,
  FIXTURE_THREADS,
  HOME_DAY_THREAD,
  OPENCODE_THREAD,
  fixtureRunnerChoice,
  IMAGE,
  isApiKeyProvider,
  minutesAgo,
  SIZE_LABELS,
  STEP_DEFS,
  THREADS_BASE_TIME,
  uuid,
  waitingOnRunner,
  type FixtureBucket,
  type FixtureThread,
  type Project,
  type RunnerChoiceFixture,
  type WaitingRunner,
} from './threads-fixtures';
import { resetMockRunners } from './runners';
import { mockFiles } from './file-state';
import { mockState } from './state';
import {
  builtinSummaries,
  checkFiles,
  fixtureSkills,
  historyOf,
  parseFrontmatter,
  readZipFiles,
  skillOf,
  summaryOf,
  versionOf,
  type SkillRecord,
} from './threads-skills';
import { createMockRefResolver } from '@/shell/mocks/resolver';
import { resolveMockNote } from './notes';
import { mockTasks, resolveMockTaskRef } from './tasks';

/**
 * `/api/v1/threads*` for `pnpm dev:mock` and the tests (AG6b D15): AG6a's contract with its rules
 * where the screens depend on them, plus the provisional routes of AG6b D2.6 (events, blobs,
 * messages, interrupt, driver switch, approvals, presence, pull requests). The server's
 * behaviour is kept: 422 pointers, 409 reasons in `reason`, 412 on a stale `If-Match`, 428 without
 * it, idempotent replays, `404` for a thread the caller cannot see. Writes send the realtime
 * `change` frames of the server's feed (`entity:TH-n` and `collection:threads`) and the chat
 * events go out on `channel:thread:TH-n/output` (persisted; replayed on `sub.from`); the streaming
 * deltas on `.../delta` are ephemeral.
 *
 * Time does not run in tests: a thread that is provisioning moves one step per
 * `advanceMockThread(key)`, and an agent turn is played with `playMockTurn(key)`. With
 * `mockThreads.autoplay` on (`pnpm dev:mock`) timers do both.
 *
 * Test toggles live on `mockThreads`; `resetMockThreads()` restores the data and clears them.
 */

export interface ThreadRecord {
  thread: Thread;
  events: ThreadEventV1[];
  approvals: ApprovalView[];
  /** The bucket holding this thread's lease. */
  bucketId: string | null;
  /** The next offset on the delta channel. */
  deltaOffset: number;
  /** A turn is running (a message sent now waits for the next turn). */
  turnOpen: boolean;
  /** Messages posted while a turn ran, in order (their `seq`). */
  queuedMessages: number[];
  turn: number;
  /**
   * A switch asked for while a turn ran: the agent moves when the turn ends, never cut (THR-FR-51,
   * OS5c-3 D1). A newer switch replaces it; one back to the current driver cancels it.
   */
  pendingDriver?: 'chat' | 'console' | undefined;
  /** The first message of a thread created with `hold_first_input`, until `first-input` (TC6). */
  heldDraft?: string;
}

export interface BucketRecord extends Omit<PoolBucket, 'in_use' | 'holders' | 'credential'> {
  credential: PoolBucket['credential'];
}

export interface ThreadsRequestLog {
  method: string;
  path: string;
  idempotencyKey: string | null;
  ifMatch: string | null;
  body: unknown;
}

export interface MockThreads {
  threads: Map<string, ThreadRecord>;
  buckets: Map<string, BucketRecord>;
  blobs: Map<string, string>;
  acceptances: PooledAcceptance[];
  /** The projects of Admin > Projects (D11), by id. */
  projects: Map<string, Project>;
  /** The library skills of Admin > Skills (ADR-0094), by id. */
  skills: Map<string, SkillRecord>;
  nextNumber: number;
  /** The runners of the New thread dialog and the defaults (OV4e); tests and stories change them. */
  runnerChoice: RunnerChoiceFixture;
  /** `pnpm dev:mock` turns this on: provisioning and agent turns run on timers. */
  autoplay: boolean;
  /** How `message.agent.delta` text is sent (AG6b D2.5): the whole text so far, or just the new part. */
  /** `threads.codex_enabled` (on by default, as on the server); tests turn Codex off. */
  codexEnabled: boolean;
  /**
   * The agents' own listing on this computer (OS5b-1), read while the options list the managed
   * local runner: absent lists what the image lists, `missing` is no CLI there, and a listing
   * replaces the models. Tests set it.
   */
  hostCatalog: Partial<
    Record<ThreadAgent, 'missing' | { default_model: string; model_options: ModelOption[] }>
  >;
  /**
   * The check of OpenCode's models on this computer (OS5d-1): `?check=opencode` answers `running`
   * with the last list, the next read `done`, or `failed` while `hostCheckFails` is set.
   */
  hostCheck: 'running' | 'done' | 'failed';
  hostCheckFails: boolean;
  /** Why a thread would queue when no seat is free (`CapacityPreview.reason`); tests set it. */
  queueReason: NonNullable<CapacityPreview['reason']>;
  /** False answers `503 seat_store_unconfigured` to credential writes. */
  seatStoreConfigured: boolean;
  /** Users who have no eligible seat: accepting a handover to them is `409 no_eligible_seat`. */
  noEligibleSeat: Set<string>;
  /**
   * Fail the next `times` writes with `status`; `code` (default `internal` or `validation_failed`)
   * and `reason` shape the problem, such as `403 forbidden` with `agents_frozen`.
   */
  failWrites:
    { status: number; times: number; detail?: string; code?: string; reason?: string } | undefined;
  /** The next n writes commit, but their responses are lost (a network error reaches the client). */
  dropResponses: number;
  /** Hold every response for this long (ms). */
  delayMs: number;
  /** The ports each thread's machine serves (`GET /threads/{key}/previews`, AG4). */
  previews: Map<string, ConsolePreview[]>;
  /** Writes received, in order. */
  writes: ThreadsRequestLog[];
  /** `:presence` posts received. */
  presence: { key: string; userId: string; at: string }[];
  /** Console tickets issued (`POST /threads/{key}/console/ticket`, AG4), in order. */
  tickets: { key: string; userId: string; mode: 'interactive' | 'read-only' }[];
  /** Pending timers of the autoplay. */
  timers: Set<ReturnType<typeof setTimeout>>;
}

// ---------------------------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------------------------

const nameOf = (userId: string): string => findMockUser(userId)?.user.display_name ?? 'Someone';

const outputTopic = (key: string): string => `channel:thread:${key}/output`;
const deltaTopic = (key: string): string => `channel:thread:${key}/delta`;

const fixtureProject = (name: string | undefined) => {
  const p = FIXTURE_PROJECTS.find((x) => x.name === name);
  return p ? { id: p.id, name: p.name, slug: slug(p.name) } : null;
};

const PILL: Record<ThreadStatus, ThreadPill> = {
  queued: 'queued',
  provisioning: 'starting',
  resuming: 'starting',
  idle: 'idle',
  running: 'running',
  suspended: 'suspended',
  done: 'done',
  failed: 'failed',
};

/**
 * The server's pill rule (`ThreadStatus::pill`, threads-composer D3): a thread that has not ended
 * and has a pending approval waits for the person, as does an idle thread whose approval timed
 * out; any other idle thread is Idle.
 */
export function pillOf(
  status: ThreadStatus,
  waiting: Thread['waiting_reason'] | undefined,
  pending: number,
): ThreadPill {
  if (pending > 0 && status !== 'done' && status !== 'failed') return 'waiting_for_you';
  if (status === 'idle' && waiting === 'approval') return 'waiting_for_you';
  return PILL[status];
}

/** The pending approvals of a record (the mock keeps one generation). */
const pendingOf = (rec: Pick<ThreadRecord, 'approvals'>): number =>
  rec.approvals.filter((a) => a.status === 'pending').length;

/** The server's agent vocabulary (`ThreadAgent`). */
const MOCK_AGENTS: readonly ThreadAgent[] = ['claude', 'codex', 'opencode'];

/** The repeatable `agent` include-list of the list and the counts: `422 /agent` for an unknown id. */
function agentFilter(params: URLSearchParams): ThreadAgent[] | Response {
  const agents: ThreadAgent[] = [];
  for (const value of params.getAll('agent')) {
    const agent = MOCK_AGENTS.find((a) => a === value);
    if (!agent) return invalid('/agent', 'That is not an agent of this instance.');
    if (!agents.includes(agent)) agents.push(agent);
  }
  return agents;
}
const OPEN: readonly ThreadStatus[] = [
  'queued',
  'provisioning',
  'idle',
  'running',
  'suspended',
  'resuming',
];
const isOpen = (status: ThreadStatus): boolean => OPEN.includes(status);

/** The statuses the counts report as running (the server's `running` count). */
const RUNNING_STATUSES: readonly ThreadStatus[] = ['running', 'provisioning', 'resuming'];
/** Statuses in which a lease is held (suspended and queued hold none). */
const HOLDS_LEASE: readonly ThreadStatus[] = ['provisioning', 'idle', 'running', 'resuming'];

const STEP_SECONDS = [2, 14, 3, 9, 6, 4, 2];

function stepViews(
  agent: ThreadAgent,
  states: Partial<Record<string, StepView['state']>>,
  startedMsAgo: number,
): StepView[] {
  let cursor = THREADS_BASE_TIME - startedMsAgo;
  return STEP_DEFS.map(([key, label], index) => {
    const state = states[key] ?? 'pending';
    const seconds = STEP_SECONDS[index] ?? 3;
    const started = state === 'pending' ? null : new Date(cursor).toISOString();
    cursor += seconds * 1000;
    const finished = state === 'done' || state === 'failed' ? new Date(cursor).toISOString() : null;
    return {
      key,
      label:
        key === 'start_agent' ? `Starting ${agent === 'codex' ? 'Codex' : 'Claude Code'}` : label,
      state,
      started_at: started,
      finished_at: finished,
      detail: state === 'failed' ? 'Could not fetch the repository' : null,
    };
  });
}

function taskChip(ref: string, fallbackTitle: string, fallbackState: string): EntityChip {
  const found = mockTasks.items.get(ref);
  return {
    ref,
    title: found?.title ?? fallbackTitle,
    chip_state: found?.status ?? fallbackState,
    state: 'active',
  };
}

function build(fixture: FixtureThread): ThreadRecord {
  const key = `TH-${String(fixture.number)}`;
  const created = createdAt(fixture);
  const events: ThreadEventV1[] = fixture.script.events.map((e, index) => ({
    v: 1,
    thread: key,
    seq: index + 1,
    at: new Date(Date.parse(created) + e.atMin * 60_000).toISOString(),
    ...(e.turn === undefined ? {} : { turn: e.turn }),
    ...(e.parent === undefined ? {} : { parent: e.parent }),
    origin: e.origin,
    kind: e.kind,
    data: e.data,
  })) as ThreadEventV1[];
  const bucket = fixture.bucket
    ? FIXTURE_BUCKETS.find((b) => b.label === fixture.bucket)
    : undefined;
  const ended = fixture.endedMin === undefined ? null : minutesAgo(fixture.endedMin);
  const states: Partial<Record<string, StepView['state']>> =
    fixture.steps ??
    (fixture.status === 'queued'
      ? {}
      : Object.fromEntries(STEP_DEFS.map(([k]) => [k, 'done' as const])));
  const lastEvent = events.at(-1);
  const failed = fixture.failure;
  const thread: Thread = {
    id: uuid('d100', fixture.number),
    key,
    version: 1,
    kind: fixture.loopRun ? 'loop_run' : 'interactive',
    title: fixture.title,
    status: fixture.status,
    pill: pillOf(fixture.status, fixture.waiting_reason ?? null, 0),
    waiting_reason: fixture.waiting_reason ?? null,
    pending_approvals: 0,
    queue_position: fixture.queuePosition ?? null,
    queue_estimate:
      fixture.queueEstimateMin === undefined ? null : minutesAgo(fixture.queueEstimateMin),
    agent: fixture.agent,
    owner_id: fixture.owner,
    task: fixture.task
      ? taskChip(fixture.task.ref, fixture.task.title, fixture.task.chip_state)
      : null,
    loop_run: fixture.loopRun ?? null,
    result: fixture.result ?? null,
    failure: failed ? { class: failed.class, detail: failed.detail } : null,
    created_at: created,
    updated_at: lastEvent?.at ?? created,
    finished_at: ended,
    goal: fixture.goal,
    model: fixture.model,
    effort: fixture.effort ?? null,
    fast: fixture.fast ?? false,
    context_usage: fixture.context_usage ?? null,
    model_controls: true,
    plan_mode: true,
    autonomy: fixture.autonomy,
    driver: fixture.driver ?? 'none',
    size: fixture.size,
    image_channel: 'stable',
    keep_awake_until: null,
    private: fixture.private ?? false,
    members: [
      { user_id: fixture.owner, role: 'owner', added_at: created },
      ...(fixture.collaborators ?? []).map((user_id) => ({
        user_id,
        role: 'collaborator' as const,
        added_at: created,
      })),
      ...(fixture.viewers ?? []).map((user_id) => ({
        user_id,
        role: 'viewer' as const,
        added_at: created,
      })),
    ],
    steps: stepViews(fixture.agent, states, fixture.createdMin * 60_000),
    machine: fixture.machine
      ? {
          label: fixture.machine.label,
          zone: fixture.machine.zone,
          size: fixture.size,
          image: IMAGE,
          started_at: created,
        }
      : null,
    bucket: bucket
      ? {
          label: bucket.label,
          plan: bucket.plan,
          five_hour_pct: bucket.five_hour_pct ?? null,
          weekly_pct: bucket.weekly_pct ?? null,
        }
      : null,
    project: fixtureProject(fixture.project),
    repos: fixture.repos.map(([repo, branch]) => ({
      repo,
      branch,
      base_branch: 'main',
      created_branch: branch !== 'main',
    })),
    context: (fixture.context ?? []).map((c, index) => ({
      id: uuid('d200', fixture.number * 10 + index),
      entity: { ref: c.ref, title: c.title, chip_state: c.chip_state, state: 'active' as const },
      note: c.note,
      added_by: fixture.owner,
      added_at: created,
    })),
    git: fixture.git
      ? {
          repos: fixture.git.map(({ repo, ahead, files }) => ({
            repo,
            branch: fixture.repos.find(([r]) => r === repo)?.[1] ?? null,
            ahead,
            files_changed: files.length,
            additions: files.reduce((sum, [, additions]) => sum + additions, 0),
            deletions: files.reduce((sum, [, , deletions]) => sum + deletions, 0),
            files: files.map(([path, additions, deletions, status]) => ({
              path,
              additions,
              deletions,
              status,
            })),
            more: 0,
          })),
          reported_at: minutesAgo(1),
        }
      : null,
    pull_requests: (fixture.prs ?? []).map((pr, index) => ({
      id: uuid('d300', fixture.number * 10 + index),
      repo: pr.repo,
      number: pr.number,
      url: `https://github.example/acme/${pr.repo}/pull/${String(pr.number)}`,
      head_branch: fixture.repos.find(([r]) => r === pr.repo)?.[1] ?? null,
      state: pr.state,
      draft: pr.draft ?? false,
      status: pr.status ?? (pr.state === 'open' && pr.draft ? 'draft' : pr.state),
      checks: pr.checks ?? { total: 0, failed: 0, pending: 0 },
      base_ref: pr.base_ref ?? null,
    })),
    usage: {
      models: fixture.usage ?? [],
      machine_seconds: fixture.machineSeconds ?? 0,
    },
    sandbox: fixture.machine
      ? {
          id: `th-${String(fixture.number)}`,
          desired_state:
            fixture.status === 'suspended'
              ? 'suspended'
              : fixture.status === 'done'
                ? 'finished'
                : 'running',
          state:
            fixture.status === 'suspended'
              ? 'suspended_hot'
              : fixture.status === 'done'
                ? 'terminated'
                : 'ready',
          generation: 1,
          attempt: 1,
          dirty: fixture.dirty ?? false,
        }
      : null,
    ...(fixture.runner === undefined ? {} : { runner: fixture.runner }),
    handover: null,
    created_by: fixture.owner,
    last_activity_at: lastEvent?.at ?? null,
    capacity_resumes_at: null,
    harness: fixture.wrapt ?? null,
    skills: [
      ...(fixture.skills ?? []).map(([name, version]) => ({ name, version, builtin: false })),
      ...(fixture.wrapt?.skills ?? []).map((name) => ({ name, version: null, builtin: true })),
    ],
  };
  const approvals = approvalsOf(events);
  thread.pending_approvals = pendingOf({ approvals });
  thread.pill = pillOf(thread.status, thread.waiting_reason, thread.pending_approvals);
  return {
    thread,
    events,
    approvals,
    bucketId: bucket?.id ?? null,
    deltaOffset: 1,
    turnOpen: fixture.status === 'running',
    queuedMessages: [],
    turn: events.filter((e) => e.kind === 'turn.started').length,
  };
}

function bucketRecord(f: FixtureBucket): BucketRecord {
  const { credentialType, fingerprint, ...rest } = f;
  return {
    ...rest,
    credential: {
      credential_type: credentialType,
      fingerprint,
      created_at: minutesAgo(60 * 24 * 20),
      rotated_at: null,
    },
  };
}

function initial(): Pick<
  MockThreads,
  | 'threads'
  | 'buckets'
  | 'blobs'
  | 'acceptances'
  | 'projects'
  | 'skills'
  | 'nextNumber'
  | 'runnerChoice'
  | 'previews'
> {
  const threads = new Map(FIXTURE_THREADS.map((f) => [`TH-${String(f.number)}`, build(f)]));
  // TH-1's dev server came up with its pull request.
  const linked = threads
    .get('TH-1')
    ?.events.find((e) => (e.data as { code?: string }).code === 'pr.linked');
  const seen = linked
    ? new Date(Date.parse(linked.at) + 1000).toISOString()
    : new Date(THREADS_BASE_TIME).toISOString();
  return {
    threads,
    previews: new Map<string, ConsolePreview[]>([
      [
        'TH-1',
        [
          {
            port: 3000,
            process: 'vite',
            url: 'https://preview.example/th-1/3000',
            first_seen_at: seen,
            last_seen_at: seen,
          },
        ],
      ],
    ]),
    buckets: new Map(FIXTURE_BUCKETS.map((f) => [f.id, bucketRecord(f)])),
    blobs: new Map(Object.entries(FIXTURE_BLOBS)),
    acceptances: [
      {
        id: uuid('c200', 1),
        accepted_by: MOCK_USERS[0]?.user.id ?? '',
        accepted_at: new Date(THREADS_BASE_TIME - 86_400_000).toISOString(),
        note: 'Shared logins are fine for the pool',
        reference: 'N-1',
      },
    ],
    projects: new Map(FIXTURE_PROJECTS.map((p) => [p.id, structuredClone(p)])),
    skills: new Map(fixtureSkills().map((k) => [k.id, k])),
    nextNumber: FIXTURE_THREADS.length + 1,
    runnerChoice: fixtureRunnerChoice(),
  };
}

/**
 * The repositories of a connected GitHub App installation (OV4h): when this list is not empty,
 * `GET /threads/repos/available` answers `source: 'github'` with these, otherwise with the allow-list.
 */
export const mockGithubRepos: { repo: string; private: boolean; default_branch: string }[] = [];

/** A connected installation with the mockup's twelve repositories (the visual specs, `wrapt.mock.github`). */
export function seedMockGithubRepos(): void {
  const rows: [string, boolean, string][] = [
    ['acme-example/billing', true, 'main'],
    ['acme-example/website', false, 'main'],
    ['acme-example/infra', true, 'trunk'],
    ['wrapt-example/web', false, 'main'],
    ['wrapt-example/api', true, 'main'],
    ['wrapt-example/docs', false, 'main'],
    ['wrapt-example/cli', false, 'main'],
    ['wrapt-example/runner', true, 'develop'],
    ['wrapt-example/design', true, 'main'],
    ['acme-example/mobile', true, 'main'],
    ['acme-example/analytics', true, 'main'],
    ['acme-example/handbook', false, 'main'],
  ];
  mockGithubRepos.length = 0;
  for (const [repo, isPrivate, defaultBranch] of rows) {
    mockGithubRepos.push({ repo, private: isPrivate, default_branch: defaultBranch });
  }
}

export const mockThreads: MockThreads = {
  ...initial(),
  autoplay: false,
  codexEnabled: true,
  hostCatalog: {},
  hostCheck: 'done',
  hostCheckFails: false,
  queueReason: 'capacity',
  seatStoreConfigured: true,
  noEligibleSeat: new Set(),
  failWrites: undefined,
  dropResponses: 0,
  delayMs: 0,
  writes: [],
  presence: [],
  tickets: [],
  timers: new Set(),
};

const store = idempotencyStore();

function seedStreams(): void {
  for (const rec of mockThreads.threads.values())
    seedStream(
      outputTopic(rec.thread.key),
      rec.events.map((event) => ({ offset: event.seq, data: event })),
    );
}

/**
 * The owner's case of OS5b-1: only a ChatGPT account is connected, so Codex is the default and
 * Claude Code and OpenCode say why they cannot be used. The visual specs and `dev:mock` pick it
 * with `localStorage['wrapt.mock.agents'] = 'codex-only'`.
 */
export function seedMockOnlyCodex(): void {
  for (const [id, b] of mockThreads.buckets)
    if (b.provider !== 'openai') mockThreads.buckets.delete(id);
  mockThreads.codexEnabled = true;
}

/**
 * The mockup's world for the side-by-side comparison (rule 6): Claude Code and Codex connected,
 * OpenCode without an API key. `localStorage['wrapt.mock.agents'] = 'no-api-keys'`.
 */
export function seedMockNoApiKeys(): void {
  for (const [id, b] of mockThreads.buckets)
    if (isApiKeyProvider(b.provider)) mockThreads.buckets.delete(id);
}

/**
 * A computer whose OpenCode has local models and no API key (OS5d-1): Wrapt runs on it, so new
 * threads start in a worktree there. `localStorage['wrapt.mock.agents'] = 'local-models'`.
 */
export function seedMockLocalModels(): void {
  seedMockNoApiKeys();
  const { runners } = mockThreads.runnerChoice;
  if (!runners.some((r) => r.name === 'managed-local'))
    runners.unshift({
      name: 'managed-local',
      kind: 'host',
      state: 'online',
      running: 0,
      local: true,
      guest_capabilities: [],
    });
  mockThreads.hostCatalog.opencode = {
    default_model: 'ollama/qwen3.8:27b',
    model_options: [
      ...FIXTURE_MODEL_OPTIONS.opencode,
      ...FIXTURE_OPENCODE_SNAPSHOTS,
      ...FIXTURE_LOCAL_MODELS,
    ],
  };
}

export function resetMockThreads(): void {
  for (const timer of mockThreads.timers) clearTimeout(timer);
  mockThreads.timers.clear();
  Object.assign(mockThreads, initial());
  mockThreads.autoplay = false;
  mockThreads.codexEnabled = true;
  mockThreads.hostCatalog = {};
  mockThreads.hostCheck = 'done';
  mockThreads.hostCheckFails = false;
  mockThreads.queueReason = 'capacity';
  mockThreads.seatStoreConfigured = true;
  mockThreads.noEligibleSeat = new Set();
  mockThreads.failWrites = undefined;
  mockThreads.dropResponses = 0;
  mockThreads.delayMs = 0;
  mockThreads.writes = [];
  mockThreads.presence = [];
  mockThreads.tickets = [];
  mockGithubRepos.length = 0;
  store.clear();
  resetMockRunners();
  seedStreams();
}
resetMockThreads();

/**
 * Home's HL4 day (`wrapt.mock.homeDay`, plan E10): adds TH-11, Maya's thread that failed at 08:00
 * in Berlin on 2026-10-20, to the live state. Idempotent; `resetMockThreads()` drops it.
 */
export function seedMockHomeDayThreads(): void {
  seedMockThread(HOME_DAY_THREAD);
}

/**
 * An OpenCode thread with the agent in its Console (OS5c-2), `wrapt.mock.opencode` = `console`.
 * Idempotent, as above.
 */
export function seedMockOpenCodeThread(): void {
  seedMockThread(OPENCODE_THREAD);
}

/** Adds one fixture thread with its events to the live state. Idempotent, as above. */
export function seedMockThread(fixture: FixtureThread): void {
  const key = `TH-${String(fixture.number)}`;
  if (mockThreads.threads.has(key)) return;
  const rec = build(fixture);
  mockThreads.threads.set(key, rec);
  mockThreads.nextNumber = Math.max(mockThreads.nextNumber, fixture.number + 1);
  seedStream(
    outputTopic(key),
    rec.events.map((event) => ({ offset: event.seq, data: event })),
  );
}

// ---------------------------------------------------------------------------------------------
// Access
// ---------------------------------------------------------------------------------------------

type ThreadRole = 'owner' | 'collaborator' | 'viewer';

function roleIn(rec: ThreadRecord, userId: string): ThreadRole | null {
  return rec.thread.members.find((m) => m.user_id === userId)?.role ?? null;
}

const isAdmin = (auth: Authed): boolean => roleOf(auth) === 'admin';

function canSee(rec: ThreadRecord, auth: Authed): boolean {
  if (roleIn(rec, auth.session.userId) !== null) return true;
  return !rec.thread.private && roleOf(auth) !== 'guest';
}

/** Owner or administrator: patch, lifecycle, members, handover. */
const manages = (rec: ThreadRecord, auth: Authed): boolean =>
  roleIn(rec, auth.session.userId) === 'owner' || isAdmin(auth);

/** Owner or collaborator: messages, approvals, interrupt, the driver, the console (`Caps::talks`). */
const talks = (rec: ThreadRecord, auth: Authed): boolean => {
  const role = roleIn(rec, auth.session.userId);
  return role === 'owner' || role === 'collaborator';
};

/** Owner, collaborator or administrator: add and remove context, link a pull request (`Caps::drives`). */
const drives = (rec: ThreadRecord, auth: Authed): boolean => talks(rec, auth) || isAdmin(auth);

/**
 * The files mock's view of thread `key` (TC6): the signed-in user's role, `null` for someone who
 * can see a public thread without a role, `undefined` when the thread is not visible.
 */
export function mockThreadFileRole(
  key: string,
  userId: string | undefined,
): ThreadRole | null | undefined {
  const rec = mockThreads.threads.get(key);
  if (!rec || !userId) return undefined;
  const role = roleIn(rec, userId);
  return role === null && rec.thread.private ? undefined : role;
}

/** Whether thread `key` takes new files: not a loop run and not finished (Threads' policy). */
export function mockThreadTakesFiles(key: string): boolean {
  const rec = mockThreads.threads.get(key);
  return rec !== undefined && rec.thread.kind !== 'loop_run' && rec.thread.status !== 'done';
}

// ---------------------------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------------------------

const noStore = { 'Cache-Control': 'no-store' };
const reason = (value: string) => ({ reason: value }) as unknown as Partial<ProblemDocument>;
const forbidden = (detail = 'You cannot change this thread.') =>
  problem(403, 'forbidden', 'This request was refused', { detail });
const notFound = (what = 'Thread') => problem(404, 'not_found', `${what} not found`);
const invalid = (pointer: string, message: string, extra: Record<string, unknown> = {}) =>
  problem(422, 'validation_failed', 'Invalid request', {
    detail: message,
    errors: [{ pointer, code: 'invalid', message }],
    ...extra,
  });
const conflict = (why: string, detail: string) =>
  problem(409, 'conflict', 'This cannot be done now', { detail, ...reason(why) });

/** The files a message names (TC6): at most 10, each ready and this thread's; else the `422`. */
function messageFiles(
  rec: ThreadRecord,
  raw: unknown,
): Response | { name: string; file_id: string }[] {
  const ids = Array.isArray(raw) ? raw.map(String) : [];
  if (ids.length > 10) return invalid('/attachments', 'A message can have at most 10 files.');
  const files: { name: string; file_id: string }[] = [];
  for (const id of ids) {
    const meta = mockFiles.items.get(id);
    if (!meta || meta.owner_ref !== rec.thread.key || meta.status !== 'ready')
      return invalid('/attachments', 'That file is not available.');
    files.push({ name: meta.filename, file_id: meta.id });
  }
  return files;
}

function injectedFailure(): Response | undefined {
  const failure = mockThreads.failWrites;
  if (failure && failure.times > 0) {
    failure.times -= 1;
    const code = failure.code ?? (failure.status >= 500 ? 'internal' : 'validation_failed');
    return problem(failure.status, code, code, {
      ...(failure.detail === undefined ? {} : { detail: failure.detail }),
      ...(failure.reason === undefined ? {} : reason(failure.reason)),
    });
  }
  return undefined;
}

async function readBody(request: Request): Promise<unknown> {
  const text = await request.text();
  if (text === '') return undefined;
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return Symbol.for('invalid-json');
  }
}

const str = (value: unknown): string => (typeof value === 'string' ? value : '');
const oneOf = (value: unknown, allowed: readonly string[]): boolean =>
  typeof value === 'string' && allowed.includes(value);
const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

interface WriteContext {
  auth: Authed;
  body: Record<string, unknown>;
  request: Request;
}

/**
 * The shared shape of a write: session and CSRF, the body (an object, or absent), the log, the
 * injected failure and delay, and the `Idempotency-Key` replay of a success.
 */
async function write(
  request: Request,
  options: { body?: 'required' | 'optional' | 'none' },
  run: (context: WriteContext) => Response | Promise<Response>,
): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const raw = await readBody(request);
  mockThreads.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    body: typeof raw === 'symbol' ? undefined : raw,
  });
  if (mockThreads.delayMs > 0) await delay(mockThreads.delayMs);
  const failure = injectedFailure();
  if (failure) return failure;
  const mode = options.body ?? 'optional';
  if (typeof raw === 'symbol' || (raw !== undefined && !isRecord(raw)))
    return invalid('', 'The body must be a JSON object.');
  if (mode === 'required' && raw === undefined) return invalid('', 'The body is required.');
  const body = raw ?? {};
  const userId = auth.session.userId;
  const release = await store.lock(request, userId);
  try {
    const replay = store.replay(request, userId, body);
    if (replay) return replay;
    const response = await run({ auth, body, request });
    const kept = response.ok ? store.remember(request, userId, body, response) : response;
    if (mockThreads.dropResponses > 0) {
      mockThreads.dropResponses -= 1;
      return HttpResponse.error();
    }
    return kept;
  } finally {
    release();
  }
}

async function read(): Promise<Authed | Response> {
  const auth = authenticate();
  if (mockThreads.delayMs > 0) await delay(mockThreads.delayMs);
  return auth;
}

function find(param: string, auth: Authed): ThreadRecord | Response {
  const rec = mockThreads.threads.get(decodeURIComponent(param).toUpperCase());
  return rec && canSee(rec, auth) ? rec : notFound();
}

/** Requires the `If-Match` header; the version must be current. */
function precondition(request: Request, rec: ThreadRecord, body?: unknown): Response | undefined {
  const expected = expectedVersion(request, body);
  if (expected instanceof Response) return expected;
  if (expected === undefined)
    return problem(428, 'precondition_required', 'Send If-Match with the version you read');
  if (expected !== rec.thread.version)
    return problem(412, 'version_conflict', 'This thread changed since it was read', {
      current_version: rec.thread.version,
      current: toThread(rec),
    });
  return undefined;
}

// ---------------------------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------------------------

function bucketOf(id: string | null): BucketRecord | undefined {
  return id === null ? undefined : mockThreads.buckets.get(id);
}

/**
 * The thread's subagents (TC7) as the server reads them from its projection: one per subagent-family
 * call of the main agent; `waiting` while an approval of its own is pending, `stopped` once the
 * thread no longer runs. At most 20, waiting and running first, then the latest started.
 */
function subagentsOf(rec: ThreadRecord): SubagentView[] {
  const waitingOn = new Set(
    rec.approvals.filter((a) => a.status === 'pending' && a.subagent).map((a) => a.subagent),
  );
  const ended = new Map<string, ThreadEventV1>();
  for (const e of rec.events)
    if (e.kind === 'tool.completed' && e.parent === undefined) ended.set(e.data.call_id, e);
  const views: SubagentView[] = [];
  for (const e of rec.events) {
    if (e.kind !== 'tool.started' || e.parent !== undefined || e.data.family !== 'subagent')
      continue;
    const input = (e.data.input ?? {}) as Record<string, unknown>;
    const done = ended.get(e.data.call_id);
    const kind = typeof input['subagent_type'] === 'string' ? input['subagent_type'] : e.data.name;
    const description = typeof input['description'] === 'string' ? input['description'] : '';
    const status: SubagentView['status'] = done
      ? (done.data as { status?: string }).status === 'ok'
        ? 'done'
        : 'failed'
      : waitingOn.has(e.data.call_id)
        ? 'waiting'
        : rec.thread.status === 'running'
          ? 'running'
          : 'stopped';
    views.push({
      id: e.data.call_id,
      kind,
      title: description || kind,
      status,
      started_at: e.at,
      finished_at: done?.at ?? null,
    });
  }
  const rank = (s: SubagentView): number =>
    s.status === 'waiting' || s.status === 'running' ? 0 : 1;
  return views
    .reverse()
    .sort((a, b) => rank(a) - rank(b))
    .slice(0, 20);
}

function toThread(rec: ThreadRecord): Thread {
  const t = structuredClone(rec.thread);
  // A record that carries its own `subagents` (a test seeds them) keeps them; else they are read
  // from the events, as the server's projection does.
  const subagents = rec.thread.subagents ?? subagentsOf(rec);
  if (subagents.length > 0) {
    t.subagents = subagents;
    t.subagent_count = Math.max(
      rec.thread.subagent_count ?? 0,
      rec.events.filter(
        (e) => e.kind === 'tool.started' && e.parent === undefined && e.data.family === 'subagent',
      ).length,
    );
  }
  t.pending_approvals = pendingOf(rec);
  t.pill = pillOf(t.status, t.waiting_reason, t.pending_approvals);
  const bucket = bucketOf(rec.bucketId);
  t.bucket = bucket
    ? {
        label: bucket.label,
        plan: bucket.plan,
        five_hour_pct: bucket.five_hour_pct ?? null,
        weekly_pct: bucket.weekly_pct ?? null,
      }
    : null;
  t.bucket_label = bucket?.label ?? null;
  return t;
}

const SUMMARY_KEYS = [
  'id',
  'key',
  'version',
  'kind',
  'title',
  'status',
  'pill',
  'waiting_reason',
  'pending_approvals',
  'queue_position',
  'queue_estimate',
  'agent',
  'owner_id',
  'task',
  'loop_run',
  'capacity_resumes_at',
  'bucket_label',
  'result',
  'failure',
  'created_at',
  'updated_at',
  'finished_at',
  'subagents',
  'subagent_count',
] as const;

function toSummary(rec: ThreadRecord): ThreadSummary {
  const full = { ...toThread(rec), bucket_label: bucketOf(rec.bucketId)?.label ?? null };
  return Object.fromEntries(SUMMARY_KEYS.map((k) => [k, full[k]])) as unknown as ThreadSummary;
}

function holdersOf(bucketId: string): EntityChip[] {
  return [...mockThreads.threads.values()]
    .filter((rec) => rec.bucketId === bucketId && HOLDS_LEASE.includes(rec.thread.status))
    .map((rec) => ({
      ref: rec.thread.key,
      title: rec.thread.title,
      chip_state: rec.thread.status,
      state: 'active' as const,
    }));
}

/** What the mock "reads" from a credential: an email anywhere in the text, the provider's usual plan. */
function detectFromSecret(
  provider: BucketRecord['provider'],
  secret: string,
): { plan: string; email: string | null } {
  // An API key says nothing about its account (OS5c-1).
  if (isApiKeyProvider(provider)) return { plan: 'API key', email: null };
  const email = /[a-z0-9._-]+@[a-z0-9-]+\.example/i.exec(secret)?.[0] ?? null;
  return { plan: provider === 'anthropic' ? 'Claude Max' : 'ChatGPT Pro', email };
}

/** The default label of a bucket (`seat_label`): `Claude seat 3`, `Anthropic API key 3`. */
const SEAT_NAME: Record<BucketRecord['provider'], string> = {
  anthropic: 'Claude seat',
  openai: 'Codex seat',
  anthropic_api: 'Anthropic API key',
  openai_api: 'OpenAI API key',
};

function toBucket(bucket: BucketRecord, admin: boolean): PoolBucket {
  const holders = holdersOf(bucket.id);
  return {
    ...structuredClone(bucket),
    in_use: holders.length,
    holders,
    credential: admin && bucket.credential ? structuredClone(bucket.credential) : null,
    last_error: admin ? (bucket.last_error ?? null) : null,
  };
}

function poolSummary(): PoolSummary {
  const usable = [...mockThreads.buckets.values()].filter(
    (b) => b.status === 'ok' || b.status === 'cooling',
  );
  const busy = usable.filter((b) => holdersOf(b.id).length > 0).length;
  return {
    busy,
    total: usable.length,
    unit: 'accounts',
    free: usable.filter((b) => b.status === 'ok' && holdersOf(b.id).length === 0).length,
    cooling: usable.filter((b) => b.status === 'cooling').length,
  };
}

// ---------------------------------------------------------------------------------------------
// Events, changes, leases
// ---------------------------------------------------------------------------------------------

function changed(
  rec: ThreadRecord,
  event: string,
  op: 'created' | 'updated',
  request?: Request,
  changes?: Record<string, { from: unknown; to: unknown }>,
): void {
  const clientKey = request?.headers.get('Idempotency-Key') ?? null;
  commitChange([`entity:${rec.thread.key}`, 'collection:threads'], {
    ref: rec.thread.key,
    event_type: `threads.thread.${event}`,
    op,
    version: rec.thread.version,
    // `ThreadUpdatedV1.changes` (AG6a payloads.rs): the changed fields with their old and new value.
    ...(changes ? { changes } : {}),
    ...(clientKey === null ? {} : { client_key: clientKey }),
  });
}

function touch(rec: ThreadRecord): void {
  rec.thread.version += 1;
  rec.thread.updated_at = new Date().toISOString();
  rec.thread.pending_approvals = pendingOf(rec);
  rec.thread.pill = pillOf(
    rec.thread.status,
    rec.thread.waiting_reason,
    rec.thread.pending_approvals,
  );
}

/** Appends a chat event and sends it on the persisted output channel. */
function append<K extends ThreadEventV1['kind']>(
  rec: ThreadRecord,
  kind: K,
  data: Extract<ThreadEventV1, { kind: K }>['data'],
  origin: ThreadEventV1['origin'] = 'chat',
): ThreadEventV1 {
  const event = {
    v: 1,
    thread: rec.thread.key,
    seq: (rec.events.at(-1)?.seq ?? 0) + 1,
    at: new Date().toISOString(),
    ...(rec.turnOpen && rec.turn > 0 ? { turn: `turn-${String(rec.turn)}` } : {}),
    origin,
    kind,
    data,
  } as ThreadEventV1;
  rec.events.push(event);
  rec.thread.last_activity_at = event.at;
  appendStream(outputTopic(rec.thread.key), event.seq, event);
  return event;
}

const system = (
  rec: ThreadRecord,
  data: Extract<ThreadEventV1, { kind: 'system' }>['data'],
): ThreadEventV1 => append(rec, 'system', data, 'system');

/** threadd moves the agent (`driver.switched`, which the chat does not draw: OS5c-3 D4). */
function moveDriver(rec: ThreadRecord, to: 'none' | 'chat' | 'console'): void {
  rec.pendingDriver = undefined;
  rec.thread.driver = to;
  system(rec, {
    code: 'driver.switched',
    text: to === 'console' ? 'Console has the agent' : to === 'chat' ? 'Chat has the agent' : '',
    ...(to === 'none' ? {} : { to }),
  });
}

/** A turn ended: a switch that waited for it happens now (OS5c-3 D1). */
function afterTurn(rec: ThreadRecord): void {
  if (rec.pendingDriver !== undefined) moveDriver(rec, rec.pendingDriver);
}

/** The provider an agent's model runs on (`pool::provider_for`): OpenCode on its vendor's API key. */
function providerOf(agent: ThreadAgent, model?: string): BucketRecord['provider'] {
  if (agent === 'codex') return 'openai';
  if (agent === 'opencode') return model?.startsWith('openai/') ? 'openai_api' : 'anthropic_api';
  return 'anthropic';
}

function freeBucket(agent: ThreadAgent, model?: string): BucketRecord | undefined {
  return [...mockThreads.buckets.values()]
    .filter(
      (b) =>
        b.provider === providerOf(agent, model) &&
        b.status === 'ok' &&
        holdersOf(b.id).length < b.slots,
    )
    .sort((a, b) => (a.weekly_pct ?? 101) - (b.weekly_pct ?? 101))[0];
}

/**
 * The runner a new thread waits for (OV4e): the runner it names, else the project's default, else
 * the instance default, when that runner is full, offline or never connected. `null` when the
 * thread can start.
 */
function waitingRunnerOf(
  named: string | null | undefined,
  project: Project | null,
): WaitingRunner | null {
  const { runners, instanceDefault, projectDefaults } = mockThreads.runnerChoice;
  const slug = project ? slugOfProject(project) : null;
  const name =
    named ?? (slug === null ? undefined : projectDefaults[slug]?.name) ?? instanceDefault?.name;
  const found = runners.find((r) => r.name === name);
  if (!found || !['full', 'offline', 'never_seen'].includes(found.state)) return null;
  return {
    name: found.name,
    state: found.state,
    running: found.running,
    max_running: found.max_running ?? null,
    last_seen: found.state === 'never_seen' ? null : (found.last_seen ?? null),
  };
}

/** Takes a lease for the thread, or queues it. Returns whether it got one. */
function admit(rec: ThreadRecord, next: 'provisioning' | 'resuming'): boolean {
  // A local model takes no account (OS5d-1 D3).
  const local = isLocalModel(rec.thread.agent, rec.thread.model);
  const bucket = local ? undefined : freeBucket(rec.thread.agent, rec.thread.model);
  if (!bucket && !local) {
    const queued = [...mockThreads.threads.values()].filter(
      (r) => r !== rec && r.thread.status === 'queued',
    );
    const cooling = [...mockThreads.buckets.values()]
      .filter(
        (b) => b.provider === providerOf(rec.thread.agent, rec.thread.model) && b.cooling_until,
      )
      .map((b) => b.cooling_until as string)
      .sort()[0];
    rec.thread.status = 'queued';
    rec.thread.queue_position = queued.length + 1;
    rec.thread.queue_estimate = cooling ?? null;
    rec.bucketId = null;
    return false;
  }
  rec.bucketId = bucket?.id ?? null;
  rec.thread.status = next;
  rec.thread.queue_position = null;
  rec.thread.queue_estimate = null;
  return true;
}

function release(rec: ThreadRecord): void {
  rec.bucketId = null;
  rec.thread.queue_position = null;
  rec.thread.queue_estimate = null;
  rec.turnOpen = false;
}

// ---------------------------------------------------------------------------------------------
// Time: provisioning and agent turns
// ---------------------------------------------------------------------------------------------

function after(ms: number, run: () => void): void {
  const timer = setTimeout(() => {
    mockThreads.timers.delete(timer);
    run();
  }, ms);
  mockThreads.timers.add(timer);
}

function startFirstTurn(rec: ThreadRecord): void {
  rec.thread.status = 'running';
  rec.turn += 1;
  rec.turnOpen = true;
  append(rec, 'turn.started', {});
}

/**
 * Moves a queued, provisioning or resuming thread one tick: a queued thread takes a lease if one
 * is free; a provisioning thread starts its next step or finishes the running one; the last step
 * ends with the agent starting its first turn. Returns whether anything changed.
 */
export function advanceMockThread(key: string): boolean {
  const rec = mockThreads.threads.get(key);
  if (!rec) return false;
  const t = rec.thread;
  if (t.status === 'queued') {
    // A thread that waits for its runner stays queued until it is moved (or the runner frees up).
    if (t.queue_reason?.startsWith('runner_')) return false;
    if (!admit(rec, 'provisioning')) return false;
    touch(rec);
    changed(rec, 'updated', 'updated');
    return true;
  }
  if (t.status === 'resuming') {
    t.status = 'idle';
    t.waiting_reason = 'reply';
    if (t.sandbox) t.sandbox = { ...t.sandbox, state: 'ready', desired_state: 'running' };
    system(rec, { code: 'resumed', text: 'Resumed', seconds: 12, image: IMAGE });
    touch(rec);
    changed(rec, 'updated', 'updated');
    return true;
  }
  if (t.status !== 'provisioning') return false;
  const now = new Date().toISOString();
  const stepsBefore = structuredClone(t.steps);
  const running = t.steps.find((s) => s.state === 'running');
  if (running) {
    running.state = 'done';
    running.finished_at = now;
  } else {
    const next = t.steps.find((s) => s.state === 'pending');
    if (next) {
      next.state = 'running';
      next.started_at = now;
      if (next.key === 'start_vm' && !t.machine)
        t.machine = {
          label: `vm-${uuid('0000', t.steps.length + Number(t.key.slice(3))).slice(-4)}`,
          zone: 'fra1',
          size: t.size,
          image: IMAGE,
          started_at: now,
        };
    }
  }
  if (t.steps.every((s) => s.state === 'done')) {
    t.sandbox = {
      id: `th-${t.key.slice(3)}`,
      desired_state: 'running',
      state: 'ready',
      generation: 1,
      attempt: 1,
      dirty: false,
    };
    t.driver = 'chat';
    startFirstTurn(rec);
  }
  touch(rec);
  changed(rec, 'updated', 'updated', undefined, {
    steps: { from: stepsBefore, to: t.steps },
  });
  return true;
}

function pump(key: string): void {
  if (!mockThreads.autoplay) return;
  after(1100, () => {
    const rec = mockThreads.threads.get(key);
    if (!rec) return;
    advanceMockThread(key);
    if (['queued', 'provisioning', 'resuming'].includes(rec.thread.status)) pump(key);
    else if (rec.thread.status === 'running') playMockTurn(key, { delayed: true });
  });
}

const SCRIPT_REPLY =
  'I looked at the repository and the context you gave me. The change is small: I will add the check, cover it with a test and leave the rest as it is.';

/**
 * Plays a short scripted agent turn on a thread: `turn.started` (if the thread has none open), a
 * tool card, `message.agent` streamed on the delta channel and then complete, `turn.completed`.
 * With `delayed` the steps run on timers (autoplay); otherwise at once (tests). Messages that were
 * queued during the turn start the next turn.
 */
export function playMockTurn(key: string, options: { delayed?: boolean } = {}): void {
  const rec = mockThreads.threads.get(key);
  if (!rec || !isOpen(rec.thread.status) || rec.thread.status === 'suspended') return;
  const run = (steps: (() => void)[]): void => {
    steps.forEach((step, i) => {
      if (options.delayed === true) after(500 + i * 700, step);
      else step();
    });
  };
  const callId = `call-${String(rec.events.length + 1)}`;
  const msgId = `msg-${String(rec.events.length + 1)}`;
  const words = SCRIPT_REPLY.split(' ');
  const chunk = Math.ceil(words.length / 3);
  const delta = (n: number): void => {
    // Incremental: only the words added since the previous delta.
    const text = words.slice((n - 1) * chunk, n * chunk).join(' ') + ' ';
    emitChunk(deltaTopic(key), rec.deltaOffset++, {
      v: 1,
      thread: key,
      origin: 'chat',
      kind: 'message.agent.delta',
      at: new Date().toISOString(),
      data: { msg_id: msgId, text },
    });
  };
  run([
    () => {
      if (!rec.turnOpen) {
        rec.turn += 1;
        rec.turnOpen = true;
        rec.thread.status = 'running';
        rec.thread.waiting_reason = null;
        append(rec, 'turn.started', {});
        touch(rec);
        changed(rec, 'updated', 'updated');
      }
    },
    () => {
      append(rec, 'tool.started', {
        call_id: callId,
        family: 'search',
        name: 'rg',
        input: { pattern: 'TODO', path: '.' },
      });
    },
    () => {
      append(rec, 'tool.completed', {
        call_id: callId,
        status: 'ok',
        summary: '3 matches',
        output: 'src/main.go:12: // TODO: handle empty input\nsrc/util.go:40: // TODO: cache',
      });
      delta(1);
    },
    () => {
      delta(2);
    },
    () => {
      delta(3);
    },
    () => {
      append(rec, 'message.agent', { msg_id: msgId, text: SCRIPT_REPLY });
      append(rec, 'turn.completed', { status: 'done' });
      rec.turnOpen = false;
      afterTurn(rec);
      const queued = rec.queuedMessages.length > 0;
      rec.queuedMessages = [];
      rec.thread.status = queued ? 'running' : 'idle';
      rec.thread.waiting_reason = queued ? null : 'reply';
      touch(rec);
      changed(rec, 'updated', 'updated');
      if (queued) playMockTurn(key, options);
    },
  ]);
}

/** Ends an open turn at once, as the agent finishing without a message (tests). */
export function completeMockTurn(
  key: string,
  status: 'done' | 'interrupted' | 'failed' = 'done',
): void {
  const rec = mockThreads.threads.get(key);
  if (!rec?.turnOpen) return;
  append(rec, 'turn.completed', { status });
  rec.turnOpen = false;
  rec.thread.status = 'idle';
  rec.thread.waiting_reason = 'reply';
  afterTurn(rec);
  touch(rec);
  changed(rec, 'updated', 'updated');
}

/**
 * Tests: threadd could not move the agent (`driver.switch.failed`, OS5c-3 D5); it stays where it
 * is, and a switch that waited is dropped.
 */
export function failMockSwitch(key: string, reason: string): void {
  const rec = mockThreads.threads.get(key);
  if (!rec) return;
  const to = rec.pendingDriver ?? (rec.thread.driver === 'console' ? 'chat' : 'console');
  const from = rec.thread.driver;
  rec.pendingDriver = undefined;
  system(rec, {
    code: 'driver.switch.failed',
    text: `Could not switch to ${to}: ${reason}${from === 'chat' ? '. Chat keeps the agent.' : '.'}`,
    to,
  });
}

/** Tests: threadd moved the agent by itself (a chat message while the console has it, THR-FR-52). */
export function setMockDriver(key: string, to: 'none' | 'chat' | 'console'): void {
  const rec = mockThreads.threads.get(key);
  if (!rec) return;
  moveDriver(rec, to);
  touch(rec);
  changed(rec, 'updated', 'updated');
}

// ---------------------------------------------------------------------------------------------
// Validation helpers
// ---------------------------------------------------------------------------------------------

const AGENTS: readonly ThreadAgent[] = ['claude', 'codex', 'opencode'];

/** The vendor of an OpenCode model (`anthropic`, `openai`): its API key, fixed once it started. */
const vendorOf = (model: string): string => model.split('/')[0] ?? model;
const SIZES: readonly SandboxSize[] = ['2x8', '4x16', '8x32', '16x64'];

function slug(text: string): string {
  return (
    text
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, '-')
      .replace(/^-|-$/g, '')
      .slice(0, 40)
      .replace(/-$/, '') || 'work'
  );
}

/** The live library skills, by name. */
const liveSkills = (): SkillRecord[] =>
  [...mockThreads.skills.values()]
    .filter((k) => k.deleted_at === null)
    .sort((a, b) => a.name.localeCompare(b.name));

// ---- Who can use each agent, and the catalogs (OS5b-1, ADR-0118 amendment 2026-12-10) ----------

/** `threads.codex_enabled` (OpenCode's switch is always on in the mock). */
const agentEnabled = (agent: ThreadAgent): boolean => agent !== 'codex' || mockThreads.codexEnabled;

/** The pool providers whose accounts run an agent: OpenCode runs on either vendor's API key. */
const AGENT_PROVIDERS: Record<ThreadAgent, readonly BucketRecord['provider'][]> = {
  claude: ['anthropic'],
  codex: ['openai'],
  opencode: ['anthropic_api', 'openai_api'],
};

/**
 * Whether the viewer has an account of `providers` (plan D3; every mock bucket is shared): one
 * that works or cools down is connected, only refused ones are an expired sign-in.
 */
function connectionOf(
  providers: readonly BucketRecord['provider'][],
): 'connected' | 'sign_in_expired' | 'not_connected' {
  const live = [...mockThreads.buckets.values()].filter(
    (b) => providers.includes(b.provider) && b.credential != null,
  );
  if (live.some((b) => b.status === 'ok' || b.status === 'cooling')) return 'connected';
  if (live.some((b) => b.status === 'unhealthy')) return 'sign_in_expired';
  return 'not_connected';
}

const AGENT_LABELS: Record<ThreadAgent, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  opencode: 'OpenCode',
};
/** What an administrator connects for an agent, in the server's words. */
const ACCOUNT_OF: Record<ThreadAgent, string> = {
  claude: 'a Claude account',
  codex: 'a Codex account',
  opencode: 'an Anthropic or OpenAI API key',
};
/** The server's sign-in-expired sentence (`options.rs` `unavailable_for`). */
function signInExpired(agent: ThreadAgent, admin: boolean): string {
  if (agent === 'opencode')
    return `The provider refused the API key. ${admin ? 'Add a working key in AI accounts.' : 'Ask an administrator to add a working key.'}`;
  const by = agent === 'claude' ? 'Claude' : 'Codex';
  return `${by} refused the account's sign-in. ${admin ? 'Sign in again in AI accounts.' : 'Ask an administrator to sign in again.'}`;
}
const POOL_HREF = '/admin/threads.pool';

type Unavailable = NonNullable<AgentOption['unavailable']>;

/** Why the viewer cannot start a thread with `agent` wherever it runs (plan D3), or `null`. */
function unavailableOf(agent: ThreadAgent, admin: boolean): Unavailable | null {
  // Members are never sent to an Admin page.
  const href = (path: string) => (admin ? { href: path } : {});
  if (!agentEnabled(agent))
    return {
      code: 'not_enabled',
      reason: 'Not enabled',
      detail: `An administrator has turned ${AGENT_LABELS[agent]} off.`,
      ...href('/admin/threads.settings'),
    };
  switch (connectionOf(AGENT_PROVIDERS[agent])) {
    case 'not_connected':
      return {
        code: 'not_connected',
        reason: 'Not connected',
        detail: admin
          ? `Connect ${ACCOUNT_OF[agent]} in AI accounts.`
          : `Ask an administrator to connect ${ACCOUNT_OF[agent]}.`,
        ...href(POOL_HREF),
      };
    case 'sign_in_expired':
      return {
        code: 'sign_in_expired',
        reason: 'Sign-in expired',
        detail: signInExpired(agent, admin),
        ...href(POOL_HREF),
      };
    default:
      return null;
  }
}

/** Whether the options list a host runner (kind `host`; the managed local runner is one). */
const hostListed = (): boolean => mockThreads.runnerChoice.runners.some((r) => r.kind === 'host');

/** Whether a model runs on this computer's own model server, without an account (OS5d-1). */
const isLocalModel = (agent: ThreadAgent, model: string): boolean =>
  agent === 'opencode' && vendorOf(model) === 'ollama';

/**
 * The whole answer for `agent` on this computer once it listed the agent (OS5d-1 D6): no CLI there,
 * what holds everywhere, or `null`, also for OpenCode with a local model and no key.
 */
function hostUnavailableOf(agent: ThreadAgent, admin: boolean): Unavailable | null {
  const everywhere = unavailableOf(agent, admin);
  if (everywhere?.code === 'not_enabled' || everywhere?.code === 'restricted_data')
    return everywhere;
  const listing = mockThreads.hostCatalog[agent];
  if (!hostListed() || listing === undefined) return everywhere;
  if (listing !== 'missing')
    return listing.model_options.some((m) => isLocalModel(agent, m.id)) ? null : everywhere;
  return {
    code: 'cli_not_found',
    reason: 'CLI not found',
    detail: `${AGENT_LABELS[agent]} is not installed on this computer. Install it, or ask an administrator to; Wrapt checks again when you open this menu.`,
    ...(admin ? { href: '/admin/threads.runners' } : {}),
  };
}

type Place = 'host' | 'remote';

/** The catalog of `agent` in a place: this computer's own listing on the host runner, else the image's. */
function catalogFor(
  agent: ThreadAgent,
  place: Place,
): { default_model: string; model_options: ModelOption[] } {
  const listing = place === 'host' && hostListed() ? mockThreads.hostCatalog[agent] : undefined;
  if (listing !== undefined && listing !== 'missing') return listing;
  return {
    default_model: FIXTURE_MODELS[agent].default_model,
    model_options: FIXTURE_MODEL_OPTIONS[agent],
  };
}

/** Where a new thread runs: the runner named, else the project's default, else the instance's. */
function placeOf(named: string | null | undefined, project: Project | undefined): Place {
  const { runners, instanceDefault, projectDefaults } = mockThreads.runnerChoice;
  const name =
    named ??
    (project ? projectDefaults[slugOfProject(project)]?.name : undefined) ??
    instanceDefault?.name;
  return runners.find((r) => r.name === name)?.kind === 'host' ? 'host' : 'remote';
}

/** The pool provider of an OpenCode model's vendor, and the vendor's name. */
const VENDOR_KEYS: Partial<Record<string, [BucketRecord['provider'], string]>> = {
  anthropic: ['anthropic_api', 'Anthropic'],
  openai: ['openai_api', 'OpenAI'],
};

/** Why the viewer cannot start an OpenCode thread on `model`: no API key of its vendor (D3). */
function modelRefusal(agent: ThreadAgent, model: string): string | null {
  if (agent !== 'opencode' || isLocalModel(agent, model)) return null;
  const vendor = VENDOR_KEYS[vendorOf(model)];
  if (vendor && connectionOf([vendor[0]]) === 'connected') return null;
  return `No ${vendor?.[1] ?? vendorOf(model)} API key is connected.`;
}

/**
 * OpenCode's default for the viewer (plan D4): Claude Code's default on an Anthropic key, else
 * Codex's on an OpenAI key, else the first model of the first connected vendor.
 */
function opencodeDefault(models: readonly ModelOption[], fallback: string): string {
  const ids = models.map((m) => m.id);
  const preferred: [string, string][] = [
    ['anthropic', FIXTURE_MODELS.claude.default_model],
    ['openai', FIXTURE_MODELS.codex.default_model],
  ];
  for (const [vendor, id] of preferred) {
    if (modelRefusal('opencode', `${vendor}/${id}`) !== null) continue;
    const pick = ids.includes(`${vendor}/${id}`)
      ? `${vendor}/${id}`
      : ids.find((m) => m.startsWith(`${vendor}/`));
    if (pick !== undefined) return pick;
  }
  return ids.find((m) => isLocalModel('opencode', m)) ?? fallback;
}

/** The permission modes per agent: Codex and OpenCode run with full access only (THR-FR-30). */
const AUTONOMY_OF: Record<ThreadAgent, AgentOption['autonomy']> = {
  claude: ['autonomous', 'ask', 'auto'],
  codex: ['autonomous'],
  opencode: ['autonomous'],
};

function optionsFor(auth: Authed): ThreadOptions {
  const admin = isAdmin(auth);
  // The messages are the server's (`options.rs`): the sentence is the contract's, not the SPA's.
  const rawPreview = (agent: ThreadAgent, bucket: BucketRecord | undefined): CapacityPreview =>
    !agentEnabled(agent)
      ? busyPreview(`${AGENT_NAMES[agent]} is not available.`)
      : bucket
        ? {
            would_queue: false,
            message: 'Starts now.',
            reason: null,
          }
        : {
            ...busyPreview('All capacity is busy; the thread will queue.'),
            reason: mockThreads.queueReason,
          };
  const capacity: Record<ThreadAgent, CapacityPreview> = {
    claude: rawPreview('claude', freeBucket('claude')),
    codex: rawPreview('codex', freeBucket('codex')),
    opencode: rawPreview(
      'opencode',
      freeBucket(
        'opencode',
        opencodeDefault(FIXTURE_MODEL_OPTIONS.opencode, FIXTURE_MODELS.opencode.default_model),
      ),
    ),
  };
  // One agent busy while the others are free: say which, when exactly one is free (options.rs).
  const freeAgents = MOCK_AGENTS.filter((a) => !capacity[a].would_queue);
  const onlyFree = freeAgents.length === 1 ? freeAgents[0] : undefined;
  if (onlyFree)
    for (const agent of MOCK_AGENTS)
      if (capacity[agent].would_queue && agentEnabled(agent))
        capacity[agent].message =
          `${AGENT_NAMES[agent]} capacity is busy (${AGENT_NAMES[onlyFree]} is free)`;
  // The admin defaults (D6): `threads.default_agent` and size.
  const setting = (key: string): unknown =>
    mockState.system.settings.find((s) => s.key === key)?.effective;
  const configured = MOCK_AGENTS.find((a) => a === setting('threads.default_agent')) ?? 'claude';
  const defaultSize = SIZES.find((size) => size === setting('threads.default_size')) ?? '4x16';
  /** The models of a catalog as the viewer sees them: whole, with what they cannot start marked (M4). */
  const view = (agent: ThreadAgent, catalog: ReturnType<typeof catalogFor>) => {
    const modelOptions = catalog.model_options.map((m) => {
      const refusal = modelRefusal(agent, m.id);
      return {
        ...structuredClone(m),
        // Each vendor's models run on that vendor's API key, so each carries its own line (D3c).
        ...(agent === 'opencode'
          ? {
              capacity: isLocalModel(agent, m.id)
                ? { would_queue: false, message: 'Starts now.', reason: null }
                : rawPreview('opencode', freeBucket('opencode', m.id)),
            }
          : {}),
        ...(refusal !== null ? { unavailable_reason: refusal } : {}),
      };
    });
    return {
      default_model:
        agent === 'opencode'
          ? opencodeDefault(modelOptions, catalog.default_model)
          : catalog.default_model,
      models: modelOptions.map((m) => m.id),
      model_options: modelOptions,
    };
  };
  const agents: AgentOption[] = MOCK_AGENTS.map((agent) => {
    const unavailable = unavailableOf(agent, admin);
    const missing = mockThreads.hostCatalog[agent] === 'missing';
    return {
      agent,
      label: AGENT_LABELS[agent],
      ...view(agent, catalogFor(agent, 'remote')),
      autonomy: [...AUTONOMY_OF[agent]],
      // Older clients disable the agent with it.
      disabled_reason: unavailable?.detail ?? null,
      unavailable,
      models_version: FIXTURE_MODEL_VERSIONS[agent],
      // This computer's own listing, while the options list a host runner and this computer
      // listed the agent or failed to, as the server (review M3).
      host:
        hostListed() && mockThreads.hostCatalog[agent] !== undefined
          ? {
              unavailable: hostUnavailableOf(agent, admin),
              check: agent === 'opencode' ? mockThreads.hostCheck : 'done',
              ...(missing
                ? {
                    default_model: FIXTURE_MODELS[agent].default_model,
                    models: [],
                    model_options: [],
                  }
                : view(agent, catalogFor(agent, 'host'))),
              models_listed_at: missing ? null : new Date(THREADS_BASE_TIME).toISOString(),
              models_version: missing ? null : FIXTURE_MODEL_VERSIONS[agent],
            }
          : null,
    };
  });
  // The agents the viewer can use first, each group in the built-in order (plan D3).
  const usable = agents.filter((a) => a.unavailable == null);
  const blocked = agents.filter((a) => a.unavailable != null);
  // The first of the admin's default, Claude Code, Codex and OpenCode the viewer can use (D4).
  const defaultAgent =
    [configured, ...MOCK_AGENTS].find((a) => unavailableOf(a, admin) === null) ?? configured;
  return {
    agents: [...usable, ...blocked],
    default_agent: defaultAgent,
    sizes: SIZES.map((size) => ({
      size,
      label: SIZE_LABELS[size],
      default: size === defaultSize,
      disabled_reason: size === '16x64' && !admin ? 'Only admins can choose this size.' : null,
    })),
    image_channels: ['stable', 'canary'],
    projects: [...mockThreads.projects.values()]
      .filter((p) => !p.archived_at)
      .map((p) => ({
        id: p.id,
        slug: slugOfProject(p),
        name: p.name,
        description: p.description,
        repos: structuredClone(p.repos),
        skills: [...(p.skills ?? [])],
        include_builtins: p.include_builtins ?? true,
        default_runner: structuredClone(
          mockThreads.runnerChoice.projectDefaults[slugOfProject(p)] ?? null,
        ),
      })),
    skills: liveSkills().map((k) => ({
      name: k.name,
      description: k.versions[0]?.description ?? '',
      latest_version: k.versions[0]?.version ?? 1,
    })),
    capacity_note: null,
    capacity,
    runners: structuredClone(mockThreads.runnerChoice.runners),
    default_runner: structuredClone(mockThreads.runnerChoice.instanceDefault),
  };
}

const AGENT_NAMES: Record<ThreadAgent, string> = {
  claude: 'Claude',
  codex: 'Codex',
  opencode: 'OpenCode',
};

const busyPreview = (message: string): CapacityPreview => ({
  would_queue: true,
  message,
  reason: null,
});

/** The refs a thread can hold: the same stand-ins `GET /refs` answers from (without importing it). */
async function resolveRef(ref: string): Promise<ResolvedRefDto | undefined> {
  const auth = authenticate();
  if (auth instanceof Response) return undefined;
  if (/^T-\d+$/i.test(ref)) return resolveMockTaskRef(ref);
  const note = resolveMockNote(ref, auth.session.userId);
  if (note) return note;
  const thread = resolveMockThread(ref, auth.session.userId);
  if (thread) return thread;
  const role = mockState.users.find((u) => u.id === auth.session.userId)?.role ?? auth.user.role;
  const answer = await createMockRefResolver({
    user: { role, dataClasses: auth.user.dataClasses.map((c) => `dc:${c}`) },
  }).resolve(ref);
  delete answer.can_restore;
  return answer;
}

const chipFromResolved = (answer: ResolvedRefDto): EntityChip => ({
  ref: answer.canonical_ref,
  title: answer.title,
  chip_state: answer.chip_state,
  state: answer.state,
});

// ---------------------------------------------------------------------------------------------
// Refs
// ---------------------------------------------------------------------------------------------

/** The answer of `GET /refs/TH-n` for a thread the user can see, or `undefined`. */
export function resolveMockThread(ref: string, userId: string): ResolvedRefDto | undefined {
  const rec = mockThreads.threads.get(ref.toUpperCase());
  if (!rec) return undefined;
  const visible =
    roleIn(rec, userId) !== null || (!rec.thread.private && findMockUser(userId)?.role !== 'guest');
  if (!visible)
    return {
      ref,
      canonical_ref: rec.thread.key,
      id: null,
      module: 'threads',
      entity_type: 'thread',
      title: null,
      chip_state: null,
      state: 'restricted',
      url: null,
    };
  return {
    ref,
    canonical_ref: rec.thread.key,
    id: rec.thread.id,
    module: 'threads',
    entity_type: 'thread',
    title: rec.thread.title,
    chip_state: rec.thread.status,
    state: 'active',
    url: `/threads/${rec.thread.key}`,
  };
}

// ---------------------------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------------------------

/** The names of a skillset: live library skills, at most 20, once each; `undefined` when absent. */
function checkSkillNames(names: string[] | null | undefined): string[] | undefined | Response {
  if (names == null) return undefined;
  if (names.length > 20) return invalid('/skills', 'Use at most 20 skills.');
  const seen = new Set<string>();
  for (const [i, name] of names.entries()) {
    const live = liveSkills().some((k) => k.name === name);
    if (!live || seen.has(name))
      return invalid(`/skills/${String(i)}`, 'That skill is not available.');
    seen.add(name);
  }
  return [...names];
}

/** The allow-list an admin binds repos from (`[threads] repos`), as `owner/name` like the Repos tab. */
const REPO_ALLOW_LIST = [
  'acme/core',
  'acme/acme-website',
  'acme/acme-promo',
  'acme/wrapt',
  'acme/acme-crm',
  'acme/halcyon',
  'acme/halcyon-docs',
  'acme/fernhill-tools',
];

/**
 * The URL slug of a mock project: the first three are the shell mock's projects (default,
 * halcyon, fernhill), so the dialog finds its repos in mock mode; others get a slug of the name.
 */
const MOCK_SLUGS = ['default', 'halcyon', 'fernhill'];
const slugOfProject = (p: Project): string => {
  const index = FIXTURE_PROJECTS.findIndex((x) => x.id === p.id);
  return MOCK_SLUGS[index] ?? slug(p.name);
};

/** A project by slug or id (live or archived). */
export const projectBySlug = (key: string): Project | undefined =>
  [...mockThreads.projects.values()].find((p) => p.id === key || slugOfProject(p) === key);

/** `GET|PATCH /threads/skillsets/{project}`: the project's library skills by id, in order. */
const skillsetView = (p: Project) => ({
  project: { id: p.id, slug: slugOfProject(p), name: p.name },
  skills: (p.skills ?? []).flatMap((name) => {
    const skill = liveSkills().find((k) => k.name === name);
    return skill ? [{ id: skill.id, name }] : [];
  }),
  include_builtins: p.include_builtins ?? true,
  version: p.version,
});

/**
 * `?project=`: the threads of a known project (slug or id); an unknown or absent one filters
 * nothing. While isolation is off the server reads every thread as the Default project's, so
 * nothing is filtered either.
 */
/** The list's order: by creation, then by number. */
const newestFirst = (
  a: { at: string; number: number },
  b: { at: string; number: number },
): number => (a.at < b.at ? 1 : a.at > b.at ? -1 : 0) || b.number - a.number;

const inProject = (key: string | null): ((rec: ThreadRecord) => boolean) => {
  if (!isMockIsolationOn()) return () => true;
  const project = key ? projectBySlug(key) : undefined;
  return (rec) => project === undefined || rec.thread.project?.id === project.id;
};

const SKILLS_ADMIN = 'Only admins change the skills library.';
const SKILLS_MEMBERS = 'Guests cannot read the skills library.';

/** A live skill, or a deleted one for an administrator; `404` otherwise. */
function skillFor(id: string, auth: Authed): SkillRecord | Response {
  const rec = mockThreads.skills.get(id);
  return rec && (rec.deleted_at === null || isAdmin(auth)) ? rec : notFound('Skill');
}

/** The `If-Match` of a skill write: required and current. */
function skillPrecondition(request: Request, rec: SkillRecord): Response | undefined {
  const expected = expectedVersion(request);
  if (expected instanceof Response) return expected;
  if (expected === undefined)
    return problem(428, 'precondition_required', 'Send If-Match with the version you read');
  if (expected !== rec.version)
    return problem(412, 'version_conflict', 'This skill changed since it was read', {
      current_version: rec.version,
    });
  return undefined;
}

function saveNewSkill(
  auth: Authed,
  name: string,
  files: SkillFile[],
  note: string | null,
): Response {
  const bad = checkFiles(name, files);
  if (bad) return invalid(bad.pointer, bad.message);
  if (liveSkills().some((k) => k.name === name))
    return problem(409, 'conflict', 'That name is taken', {
      detail: 'A skill with this name already exists.',
      ...reason('skill_name_taken'),
    });
  const rec: SkillRecord = {
    id: uuid('f100', mockThreads.skills.size + 1),
    name,
    version: 1,
    deleted_at: null,
    versions: [
      versionOf(
        1,
        files,
        note?.trim() || 'First version',
        new Date().toISOString(),
        authorName(auth),
      ),
    ],
  };
  mockThreads.skills.set(rec.id, rec);
  return HttpResponse.json(skillOf(rec), { status: 201, headers: etag(rec.version) });
}

function saveVersion(rec: SkillRecord, files: SkillFile[], note: string, auth: Authed): Response {
  const next = (rec.versions[0]?.version ?? 0) + 1;
  rec.versions.unshift(versionOf(next, files, note, new Date().toISOString(), authorName(auth)));
  rec.version += 1;
  return HttpResponse.json(skillOf(rec), { headers: etag(rec.version) });
}

const authorName = (auth: Authed): string => auth.user.user.display_name;

const POOL_ADMIN = 'Only admins manage the shared accounts.';

function bucketResponse(bucket: BucketRecord, admin: boolean, status = 200): Response {
  return HttpResponse.json(toBucket(bucket, admin), { status, headers: etag(bucket.version) });
}

function touchBucket(bucket: BucketRecord): void {
  bucket.version += 1;
  commitChange(['collection:threads'], {
    ref: bucket.id,
    event_type: 'threads.bucket.status_changed',
    op: 'updated',
    version: bucket.version,
  });
}

const threadResponse = (rec: ThreadRecord, status = 200, headers: Record<string, string> = {}) =>
  HttpResponse.json(toThread(rec), {
    status,
    headers: { ...etag(rec.thread.version), ...headers },
  });

/** Suspend and resume need `Caps::drives` (owner, collaborator or admin); the other verbs `manages`. */
const DRIVES_VERBS: readonly string[] = ['suspend', 'resume'];

/** A lifecycle verb: `If-Match`, `drives` or `manages` (see above), a status check, then `act`. */
function lifecycle(
  verb: string,
  allowed: readonly ThreadStatus[],
  act: (rec: ThreadRecord, ctx: WriteContext) => Response | undefined,
  /** AG6a G7: `:interrupt` takes no `If-Match`, lets collaborators act and answers 204. */
  light = false,
): HttpHandler {
  return http.post(`/api/v1/threads/:key\\:${verb}`, ({ params, request }) =>
    write(request, { body: 'optional' }, (ctx) => {
      const rec = find(String(params['key']), ctx.auth);
      if (rec instanceof Response) return rec;
      const allowedToAct = light
        ? talks(rec, ctx.auth)
        : DRIVES_VERBS.includes(verb)
          ? drives(rec, ctx.auth)
          : manages(rec, ctx.auth);
      if (!allowedToAct) return forbidden();
      const stale = light ? undefined : precondition(request, rec);
      if (stale) return stale;
      if (!allowed.includes(rec.thread.status))
        return conflict('invalid_state', `A ${rec.thread.status} thread cannot be ${verb}ed.`);
      const failed = act(rec, ctx);
      if (failed) return failed;
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return light ? new HttpResponse(null, { status: 204 }) : threadResponse(rec);
    }),
  );
}

export const threadHandlers: HttpHandler[] = [
  // The module's refs for the chip, the hover card and the peek; every other ref falls through.
  http.get<{ ref: string }>('/api/v1/refs/:ref', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return undefined;
    const answer = resolveMockThread(params.ref, auth.session.userId);
    return answer ? HttpResponse.json(answer, { headers: noStore }) : undefined;
  }),

  http.get('/api/v1/threads', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const params = listParams(
      request,
      ['group', 'owner', 'task', 'q', 'limit', 'cursor', 'project', 'agent'],
      ['agent'],
    );
    if (params instanceof Response) return params;
    const agents = agentFilter(params);
    if (agents instanceof Response) return agents;
    const group = params.get('group');
    if (group !== null && group !== 'open' && group !== 'finished')
      return invalid('/group', 'Use open or finished.');
    const rawLimit = params.get('limit');
    const limit = rawLimit === null ? 50 : /^\d+$/.test(rawLimit) ? Number(rawLimit) : NaN;
    if (!Number.isInteger(limit) || limit < 1 || limit > 200)
      return problem(400, 'invalid_query', 'limit must be from 1 to 200');
    const cursor = params.get('cursor');
    // A keyset cursor, as the server's: the last row of the page before, not a position.
    const after =
      cursor === null
        ? undefined
        : (decodeCursor(cursor) as { at?: unknown; number?: unknown } | undefined);
    if (cursor !== null && (typeof after?.at !== 'string' || typeof after.number !== 'number'))
      return problem(400, 'invalid_query', 'Invalid cursor');
    const owner = params.get('owner');
    const taskRef = params.get('task');
    if (taskRef !== null && !/^T-\d+$/i.test(taskRef)) return invalid('/task', 'Use a task key.');
    const needle = (params.get('q') ?? '').trim().toLowerCase();
    const scope = inProject(params.get('project'));
    const rows = [...mockThreads.threads.values()]
      .filter((rec) => canSee(rec, auth))
      .filter(scope)
      .filter((rec) =>
        group === null
          ? true
          : group === 'open'
            ? isOpen(rec.thread.status)
            : !isOpen(rec.thread.status),
      )
      .filter((rec) => owner === null || rec.thread.owner_id === owner)
      .filter((rec) => agents.length === 0 || agents.includes(rec.thread.agent))
      .filter((rec) => taskRef === null || rec.thread.task?.ref === taskRef.toUpperCase())
      .filter((rec) => needle === '' || rec.thread.title.toLowerCase().includes(needle))
      .map((rec) => ({
        rec,
        at: rec.thread.created_at,
        number: Number(rec.thread.key.slice(3)),
      }))
      .sort((a, b) => newestFirst(a, b))
      .filter((row) => after === undefined || newestFirst(after as typeof row, row) < 0);
    const items = rows.slice(0, limit);
    const last = items.at(-1);
    const body: ThreadPage = {
      items: items.map(({ rec }) => toSummary(rec)),
      next_cursor:
        last && rows.length > limit ? encodeCursor({ at: last.at, number: last.number }) : null,
    };
    return HttpResponse.json(body, { headers: noStore });
  }),

  http.get('/api/v1/threads/counts', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['owner', 'task', 'project', 'agent'], ['agent']);
    if (params instanceof Response) return params;
    const agents = agentFilter(params);
    if (agents instanceof Response) return agents;
    const owner = params.get('owner');
    const taskRef = params.get('task');
    const scope = inProject(params.get('project'));
    const visible = [...mockThreads.threads.values()]
      .filter((rec) => canSee(rec, auth))
      .filter(scope)
      .filter((rec) => owner === null || rec.thread.owner_id === owner)
      .filter((rec) => agents.length === 0 || agents.includes(rec.thread.agent))
      .filter((rec) => taskRef === null || rec.thread.task?.ref === taskRef.toUpperCase());
    const body: ThreadCounts = {
      open: visible.filter((rec) => isOpen(rec.thread.status)).length,
      finished: visible.filter((rec) => !isOpen(rec.thread.status)).length,
      running: visible.filter((rec) => RUNNING_STATUSES.includes(rec.thread.status)).length,
      mine: visible.filter((rec) => rec.thread.owner_id === auth.session.userId).length,
      by_agent: Object.fromEntries(
        MOCK_AGENTS.map((agent) => [
          agent,
          visible.filter((rec) => rec.thread.agent === agent).length,
        ]),
      ),
    };
    return HttpResponse.json(body, { headers: noStore });
  }),

  // The composer's *Branch from* names (threads-composer TC3): the project's base branches, and the
  // branches of its visible threads, newest first, without the bases; `q` filters by substring.
  http.get('/api/v1/threads/branches', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const params = listParams(request, ['project', 'q']);
    if (params instanceof Response) return params;
    const key = params.get('project');
    const project = key ? projectBySlug(key) : [...mockThreads.projects.values()][0];
    const bases = [...new Set((project?.repos ?? []).map((r) => r.base_branch))];
    const needle = (params.get('q') ?? '').toLowerCase();
    const scope = inProject(key);
    const branches = [
      ...new Set(
        [...mockThreads.threads.values()]
          .filter((rec) => canSee(rec, auth))
          .filter(scope)
          .sort((a, b) => Number(b.thread.key.slice(3)) - Number(a.thread.key.slice(3)))
          .flatMap((rec) => rec.thread.repos.map((r) => r.branch)),
      ),
    ].filter((b) => !bases.includes(b) && b.toLowerCase().includes(needle));
    const body = {
      bases: bases.filter((b) => b.toLowerCase().includes(needle)),
      branches: branches.slice(0, 50),
    };
    return HttpResponse.json(body, { headers: noStore });
  }),

  http.get('/api/v1/threads/options', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (new URL(request.url).searchParams.get('check') === 'opencode')
      mockThreads.hostCheck = 'running';
    else if (mockThreads.hostCheck === 'running')
      mockThreads.hostCheck = mockThreads.hostCheckFails ? 'failed' : 'done';
    return HttpResponse.json(optionsFor(auth), { headers: noStore });
  }),

  http.get('/api/v1/threads/pool/buckets', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const admin = isAdmin(auth);
    return HttpResponse.json(
      [...mockThreads.buckets.values()].map((b) => toBucket(b, admin)),
      { headers: noStore },
    );
  }),

  http.post('/api/v1/threads/pool/buckets', ({ request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      if (!isAdmin(auth)) return forbidden(POOL_ADMIN);
      const b = body as unknown as CreateBucket;
      if (!oneOf(b.provider, ['anthropic', 'openai', 'anthropic_api', 'openai_api']))
        return invalid('/provider', 'Use anthropic, openai, anthropic_api or openai_api.');
      const given = str(b.label).trim();
      if (given !== '' && !/^[a-z0-9][a-z0-9-]{0,59}$/.test(given))
        return invalid('/label', 'Use 1 to 60 lowercase letters, digits and hyphens.');
      const inline = b.credential ?? null;
      const expectedType = CREDENTIAL_OF[b.provider];
      if (inline && inline.credential_type !== expectedType)
        return invalid('/credential/credential_type', `Use ${expectedType} for this provider.`);
      if (inline && str(inline.secret).length < 1)
        return invalid('/credential/secret', 'The secret must not be empty.');
      if (inline && !mockThreads.seatStoreConfigured)
        return problem(503, 'service_unavailable', 'The seat store is not configured', {
          ...reason('seat_store_unconfigured'),
        });
      const detected = inline ? detectFromSecret(b.provider, str(inline.secret)) : null;
      const typedEmail = str(b.account_email).trim();
      const email = typedEmail !== '' ? typedEmail : (detected?.email ?? null);
      const typedPlan = str(b.plan).trim();
      const plan =
        typedPlan !== '' ? typedPlan : (detected?.plan ?? detectFromSecret(b.provider, '').plan);
      const seat = `${SEAT_NAME[b.provider]} ${String(
        [...mockThreads.buckets.values()].filter((x) => x.provider === b.provider).length + 1,
      )}`;
      const label = given !== '' ? given : email ? `${plan} · ${email}` : seat;
      if (!['personal', 'org_seat', 'pooled'].includes(str(b.sharing)))
        return invalid('/sharing', 'Use personal, org_seat or pooled.');
      const holder = b.holder_id ?? null;
      if (b.sharing !== 'pooled' && (holder === null || !findMockUser(holder)))
        return invalid('/holder_id', 'Choose the person who holds this seat.');
      const slots = b.slots ?? 1;
      if (!Number.isInteger(slots) || slots < 1 || slots > 20)
        return invalid('/slots', 'Use 1 to 20 slots.');
      if ([...mockThreads.buckets.values()].some((x) => x.label === label))
        return problem(409, 'conflict', 'That label exists', { detail: 'Choose another label.' });
      const bucket: BucketRecord = {
        id: uuid('c100', mockThreads.buckets.size + 100),
        label,
        provider: b.provider,
        plan,
        plan_source: typedPlan !== '' || !detected ? 'manual' : 'credential',
        account_email: email,
        sharing: b.sharing,
        holder_id: b.sharing === 'pooled' ? null : holder,
        slots,
        status: 'ok',
        cooling_until: null,
        last_error: null,
        last_checked_at: null,
        five_hour_pct: null,
        weekly_pct: null,
        credential: inline
          ? {
              credential_type: expectedType,
              fingerprint: `sha256:${str(inline.secret).length.toString(16).padStart(8, '0')}…`,
              created_at: new Date().toISOString(),
              rotated_at: null,
            }
          : null,
        version: 1,
      };
      mockThreads.buckets.set(bucket.id, bucket);
      commitChange(['collection:threads'], {
        ref: bucket.id,
        event_type: 'threads.bucket.status_changed',
        op: 'created',
        version: 1,
      });
      return bucketResponse(bucket, true, 201);
    }),
  ),

  http.patch('/api/v1/threads/pool/buckets/:id', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      if (!isAdmin(auth)) return forbidden(POOL_ADMIN);
      const bucket = mockThreads.buckets.get(String(params['id']));
      if (!bucket) return notFound('Account');
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined)
        return problem(428, 'precondition_required', 'Send If-Match with the version you read');
      if (expected !== bucket.version)
        return problem(412, 'version_conflict', 'This account changed since it was read', {
          current_version: bucket.version,
          current: toBucket(bucket, true),
        });
      const patch = body as UpdateBucket;
      if (patch.label != null) {
        const label = patch.label.trim();
        if (!/^[a-z0-9][a-z0-9-]{0,59}$/.test(label))
          return invalid('/label', 'Use 1 to 60 lowercase letters, digits and hyphens.');
        if ([...mockThreads.buckets.values()].some((x) => x.id !== bucket.id && x.label === label))
          return problem(409, 'conflict', 'That label exists', { detail: 'Choose another label.' });
        bucket.label = label;
      }
      if (typeof patch.plan === 'string') {
        // A blank plan goes back to the credential's detection; the plan stays until the next one.
        if (patch.plan.trim() === '') bucket.plan_source = 'credential';
        else {
          bucket.plan = patch.plan.trim();
          bucket.plan_source = 'manual';
        }
      }
      // Omitted keeps the email, null clears it.
      if (patch.account_email !== undefined)
        bucket.account_email = str(patch.account_email).trim() || null;
      if (patch.slots != null) {
        if (!Number.isInteger(patch.slots) || patch.slots < 1 || patch.slots > 20)
          return invalid('/slots', 'Use 1 to 20 slots.');
        bucket.slots = patch.slots;
      }
      touchBucket(bucket);
      return bucketResponse(bucket, true);
    }),
  ),

  http.post('/api/v1/threads/pool/buckets/:id/credential', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      if (!isAdmin(auth)) return forbidden(POOL_ADMIN);
      const bucket = mockThreads.buckets.get(String(params['id']));
      if (!bucket) return notFound('Account');
      if (!mockThreads.seatStoreConfigured)
        return problem(503, 'service_unavailable', 'The seat store is not configured', {
          ...reason('seat_store_unconfigured'),
        });
      const c = body as unknown as SetCredential;
      const expectedType = CREDENTIAL_OF[bucket.provider];
      if (c.credential_type !== expectedType)
        return invalid('/credential_type', `Use ${expectedType} for this provider.`);
      const secret = str(c.secret);
      if (secret.length < 1 || secret.length > 20_000)
        return invalid('/secret', 'The secret must not be empty.');
      // A deterministic rejection for tests and stories: a secret that says it is invalid.
      if (secret.toLowerCase().includes('invalid'))
        return invalid(
          '/secret',
          isApiKeyProvider(bucket.provider)
            ? 'Paste the whole API key: 20 to 400 characters with no spaces.'
            : bucket.provider === 'anthropic'
              ? 'This does not look like a Claude token.'
              : 'This does not look like a Codex auth file.',
        );
      let hash = 7;
      for (const ch of secret) hash = (hash * 31 + ch.charCodeAt(0)) >>> 0;
      const now = new Date().toISOString();
      bucket.credential = {
        credential_type: expectedType,
        fingerprint: `sha256:${hash.toString(16).padStart(8, '0')}…${secret.length.toString(16)}`,
        created_at: bucket.credential?.created_at ?? now,
        rotated_at: bucket.credential ? now : null,
      };
      if (bucket.status === 'unhealthy') {
        bucket.status = 'ok';
        bucket.last_error = null;
      }
      const detected = detectFromSecret(bucket.provider, secret);
      let warning: string | null = null;
      if (detected.email !== null) {
        // A different account is stored as the new email, and the admin is warned.
        if (
          bucket.account_email &&
          bucket.account_email.toLowerCase() !== detected.email.toLowerCase()
        )
          warning = `This credential belongs to ${detected.email}, not ${bucket.account_email}.`;
        bucket.account_email = detected.email;
      }
      if (bucket.plan_source === 'credential') bucket.plan = detected.plan;
      touchBucket(bucket);
      if (warning !== null)
        return HttpResponse.json(
          { ...toBucket(bucket, true), account_warning: warning },
          { headers: etag(bucket.version) },
        );
      // The secret is write-only: it is never in a response. 200 with the PoolBucket and its ETag,
      // as the OpenAPI and the real server answer (AG6d, threads_pool_http.rs).
      return bucketResponse(bucket, true);
    }),
  ),

  ...(['disable', 'enable', 'drain', 'check'] as const).map((verb) =>
    http.post(`/api/v1/threads/pool/buckets/:id\\:${verb}`, ({ params, request }) =>
      write(request, { body: 'optional' }, ({ auth }) => {
        if (!isAdmin(auth)) return forbidden(POOL_ADMIN);
        const bucket = mockThreads.buckets.get(String(params['id']));
        if (!bucket) return notFound('Account');
        if (verb === 'disable') bucket.status = 'disabled';
        if (verb === 'enable') {
          bucket.status = 'ok';
          bucket.last_error = null;
        }
        if (verb === 'drain') bucket.status = 'draining';
        if (verb === 'check') bucket.last_checked_at = new Date().toISOString();
        touchBucket(bucket);
        return bucketResponse(bucket, true);
      }),
    ),
  ),

  http.get('/api/v1/threads/pool/pooled-acceptance', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (!isAdmin(auth)) return forbidden(POOL_ADMIN);
    // The one table behind both screens: the acceptance the first-invite choice recorded is here too.
    const recorded = mockState.firstInvite.acceptance;
    return HttpResponse.json(
      recorded ? [recorded, ...mockThreads.acceptances] : mockThreads.acceptances,
      { headers: noStore },
    );
  }),

  http.post('/api/v1/threads/pool/pooled-acceptance', ({ request }) =>
    write(request, { body: 'optional' }, ({ auth, body }) => {
      if (!isAdmin(auth)) return forbidden(POOL_ADMIN);
      if (mockState.stepUpRequired)
        return problem(403, 'step_up_required', 'Confirm it is you', {
          detail: 'Sign in again to record the acceptance.',
        });
      const acceptance: PooledAcceptance = {
        id: uuid('c200', mockThreads.acceptances.length + 1),
        accepted_by: auth.session.userId,
        accepted_at: new Date().toISOString(),
        note: str(body['note']),
        reference: str(body['reference']),
      };
      mockThreads.acceptances.push(acceptance);
      return HttpResponse.json(acceptance, { status: 201 });
    }),
  ),

  http.get('/api/v1/threads/repos', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (!isAdmin(auth)) return forbidden('Only admins see the repository list.');
    const key = new URL(request.url).searchParams.get('project');
    const bound = key ? mockProjectRepos(key) : [];
    if (!bound) return notFound('Project');
    return HttpResponse.json(
      REPO_ALLOW_LIST.map((repo) => {
        const hit = bound.find((b) => b.repo === repo);
        return { repo, bound: hit !== undefined, base_branch: hit?.base_branch ?? null };
      }),
      { headers: noStore },
    );
  }),

  // The repositories an admin may bind (OV4h): the GitHub connection's, or the allow-list, paged.
  http.get('/api/v1/threads/repos/available', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (!isAdmin(auth)) return forbidden('Only admins see the repository list.');
    const params = listParams(request, ['project', 'q', 'limit', 'cursor']);
    if (params instanceof Response) return params;
    const rawLimit = params.get('limit');
    const limit = rawLimit === null ? 50 : /^\d+$/.test(rawLimit) ? Number(rawLimit) : NaN;
    if (!Number.isInteger(limit) || limit < 1 || limit > 200)
      return problem(400, 'invalid_query', 'limit must be from 1 to 200');
    const cursor = params.get('cursor');
    const decoded =
      cursor === null ? { offset: 0 } : (decodeCursor(cursor) as { offset?: number } | undefined);
    const start = decoded?.offset ?? Number.NaN;
    if (!Number.isInteger(start) || start < 0)
      return problem(400, 'invalid_query', 'Invalid cursor');
    const key = params.get('project');
    const bound = key ? mockProjectRepos(key) : [];
    if (!bound) return notFound('Project');
    const github = mockGithubRepos.length > 0;
    const known = new Set(mockGithubRepos.map((r) => r.repo.toLowerCase()));
    const candidates = [
      ...mockGithubRepos.map((r) => ({
        repo: r.repo,
        private: r.private,
        default_branch: r.default_branch,
        connection_id: uuid('c300', 1),
      })),
      // What works today stays in the picker: allow-list entries the installation lacks.
      ...REPO_ALLOW_LIST.filter((repo) => !known.has(repo.toLowerCase())).map((repo) => ({
        repo,
        private: null as boolean | null,
        default_branch: null as string | null,
        connection_id: null as string | null,
      })),
    ];
    const needle = (params.get('q') ?? '').trim().toLowerCase();
    const rows = candidates
      .filter((c) => needle === '' || c.repo.toLowerCase().includes(needle))
      .sort((a, b) => a.repo.toLowerCase().localeCompare(b.repo.toLowerCase()));
    return HttpResponse.json(
      {
        source: github ? 'github' : 'allow_list',
        items: rows.slice(start, start + limit).map((c) => {
          const hit = bound.find((b) => b.repo.toLowerCase() === c.repo.toLowerCase());
          return { ...c, bound: hit !== undefined, base_branch: hit?.base_branch ?? null };
        }),
        next_cursor: start + limit < rows.length ? encodeCursor({ offset: start + limit }) : null,
      },
      { headers: noStore },
    );
  }),

  // The skillset of a project (PJ5): everyone signed in reads, project and workspace admins write.
  http.get('/api/v1/threads/skillsets/:project', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const project = projectBySlug(String(params['project']));
    if (!project) return notFound('Project');
    return HttpResponse.json(skillsetView(project), { headers: etag(project.version) });
  }),

  http.patch('/api/v1/threads/skillsets/:project', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const project = projectBySlug(String(params['project']));
      if (!project) return notFound('Project');
      const projectAdmins = mockProjectAdmins(String(params['project']));
      if (!isAdmin(auth) && !projectAdmins.includes(auth.session.userId))
        return forbidden('Only project admins change the skills of a project.');
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined)
        return problem(428, 'precondition_required', 'Send If-Match with the version you read');
      if (expected !== project.version)
        return problem(412, 'version_conflict', 'The skills changed since they were read', {
          current_version: project.version,
        });
      const ids = body['skills'];
      if (ids !== undefined) {
        if (!Array.isArray(ids)) return invalid('/skills', 'Use a list of skill ids.');
        if (ids.length > 20) return invalid('/skills', 'Use at most 20 skills.');
        const names: string[] = [];
        for (const [i, id] of ids.entries()) {
          const skill = liveSkills().find((k) => k.id === id);
          if (!skill || names.includes(skill.name))
            return invalid(`/skills/${String(i)}`, 'That skill is not available.');
          names.push(skill.name);
        }
        project.skills = names;
      }
      if (typeof body['include_builtins'] === 'boolean')
        project.include_builtins = body['include_builtins'];
      project.version += 1;
      return HttpResponse.json(skillsetView(project), { headers: etag(project.version) });
    }),
  ),

  // ---- The skills library (ADR-0094): everyone signed in reads, administrators write ----------

  http.get('/api/v1/threads/skills', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return forbidden(SKILLS_MEMBERS);
    const deleted = new URL(request.url).searchParams.get('deleted') === 'true' && isAdmin(auth);
    const library = [...mockThreads.skills.values()]
      .filter((k) => deleted || k.deleted_at === null)
      .map(summaryOf);
    return HttpResponse.json(
      [...library, ...builtinSummaries()].sort((a, b) => a.name.localeCompare(b.name)),
      { headers: noStore },
    );
  }),

  http.post('/api/v1/threads/skills', ({ request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      if (!isAdmin(auth)) return forbidden(SKILLS_ADMIN);
      const b = body as unknown as CreateSkill;
      return saveNewSkill(auth, str(b.name), b.files, b.change_note ?? null);
    }),
  ),

  http.post('/api/v1/threads/skills\\:import', ({ request }) =>
    write(request, { body: 'required' }, async ({ auth, body }) => {
      if (!isAdmin(auth)) return forbidden(SKILLS_ADMIN);
      const b = body as unknown as ImportSkill;
      let files: SkillFile[];
      try {
        const raw = atob(str(b.zip_base64));
        files = await readZipFiles(Uint8Array.from(raw, (c) => c.charCodeAt(0)));
      } catch {
        return invalid('/zip_base64', 'That is not a zip file.');
      }
      const name =
        b.name?.trim() ||
        parseFrontmatter(files.find((f) => f.path === 'SKILL.md')?.content ?? '')?.name ||
        '';
      return saveNewSkill(auth, name, files, 'Imported from a zip');
    }),
  ),

  http.get('/api/v1/threads/skills/:id', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = skillFor(String(params['id']), auth);
    if (rec instanceof Response) return rec;
    return HttpResponse.json(skillOf(rec), { headers: etag(rec.version) });
  }),

  http.patch('/api/v1/threads/skills/:id', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      if (!isAdmin(auth)) return forbidden(SKILLS_ADMIN);
      const rec = skillFor(String(params['id']), auth);
      if (rec instanceof Response) return rec;
      const stale = skillPrecondition(request, rec);
      if (stale) return stale;
      const b = body as unknown as UpdateSkill;
      const files = b.files;
      const bad = checkFiles(rec.name, files);
      if (bad) return invalid(bad.pointer, bad.message);
      return saveVersion(rec, files, b.change_note?.trim() || 'Updated', auth);
    }),
  ),

  http.delete('/api/v1/threads/skills/:id', ({ params, request }) =>
    write(request, { body: 'none' }, ({ auth }) => {
      if (!isAdmin(auth)) return forbidden(SKILLS_ADMIN);
      const rec = skillFor(String(params['id']), auth);
      if (rec instanceof Response) return rec;
      rec.deleted_at = new Date().toISOString();
      rec.version += 1;
      // A deleted skill leaves every skillset (the server does the same in the delete).
      for (const p of mockThreads.projects.values())
        if ((p.skills ?? []).includes(rec.name)) {
          p.skills = (p.skills ?? []).filter((n) => n !== rec.name);
          p.version += 1;
        }
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.get('/api/v1/threads/skills/:id/versions', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = skillFor(String(params['id']), auth);
    if (rec instanceof Response) return rec;
    return HttpResponse.json(historyOf(rec), { headers: noStore });
  }),

  http.get('/api/v1/threads/skills/:id/versions/:version', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = skillFor(String(params['id']), auth);
    if (rec instanceof Response) return rec;
    const found = rec.versions.find((v) => v.version === Number(params['version']));
    return found ? HttpResponse.json(found, { headers: noStore }) : notFound('Skill version');
  }),

  http.post('/api/v1/threads/skills/:id/versions/:version\\:restore', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth }) => {
      if (!isAdmin(auth)) return forbidden(SKILLS_ADMIN);
      const rec = skillFor(String(params['id']), auth);
      if (rec instanceof Response) return rec;
      const stale = skillPrecondition(request, rec);
      if (stale) return stale;
      const old = rec.versions.find((v) => v.version === Number(params['version']));
      if (!old) return notFound('Skill version');
      return saveVersion(
        rec,
        old.files,
        `Restored v${String(old.version)}: ${old.change_note}`,
        auth,
      );
    }),
  ),

  http.delete('/api/v1/threads/pool/buckets/:id', ({ params, request }) =>
    write(request, { body: 'none' }, ({ auth }) => {
      if (!isAdmin(auth)) return forbidden(POOL_ADMIN);
      if (mockState.stepUpRequired)
        return problem(403, 'step_up_required', 'Confirm it is you', {
          detail: 'Sign in again to remove the account.',
        });
      const bucket = mockThreads.buckets.get(String(params['id']));
      if (!bucket) return notFound('Account');
      const expected = expectedVersion(request);
      if (expected instanceof Response) return expected;
      if (expected === undefined)
        return problem(428, 'precondition_required', 'Send If-Match with the version you read');
      if (expected !== bucket.version)
        return problem(412, 'version_conflict', 'This account changed since it was read', {
          current_version: bucket.version,
          current: toBucket(bucket, true),
        });
      if (holdersOf(bucket.id).length > 0)
        return problem(409, 'conflict', 'This account is in use', {
          detail: 'A thread holds this account now. Drain it and try again.',
          ...reason('bucket_in_use'),
        });
      mockThreads.buckets.delete(bucket.id);
      commitChange(['collection:threads'], {
        ref: bucket.id,
        event_type: 'threads.bucket.removed',
        op: 'deleted',
        version: bucket.version + 1,
      });
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.get('/api/v1/threads/pool/summary', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(poolSummary(), { headers: noStore });
  }),

  http.post('/api/v1/threads', ({ request }) =>
    write(request, { body: 'required' }, async ({ auth, body }) => {
      const b = body as unknown as CreateThread;
      const userId = auth.session.userId;
      const message = b.message == null ? null : str(b.message).trim();
      if (message !== null && b.goal != null && str(b.goal).trim() !== '')
        return invalid('/message', 'Send either message or goal, not both.');
      if (message !== null && (message.length < 1 || message.length > 20_000))
        return invalid('/message', 'Use 1 to 20,000 characters.');
      // The message is the goal (THR-FR-21); `goal` alone is the older, context-only way.
      const goal = message ?? str(b.goal).trim();
      const taskRef = b.task == null ? null : str(b.task).toUpperCase();
      let task: EntityChip | null = null;
      if (taskRef !== null) {
        const answer = await resolveRef(taskRef);
        if (!/^T-\d+$/.test(taskRef) || !answer || answer.state === 'unavailable')
          return invalid('/task', 'That task is not available.');
        task = chipFromResolved(answer);
      }
      if (goal.length > 20_000) return invalid('/goal', 'Use at most 20,000 characters.');
      const title = (b.title ?? '').trim();
      if (title.length > 200) return invalid('/title', 'Use at most 200 characters.');
      const defaults = optionsFor(auth);
      // Where the thread runs (thread, then project, then instance, ADR-0117): on the host runner
      // the agents' own CLIs on this computer decide too (OS5b-1).
      const runnerName = (b as { runner?: string | null }).runner;
      const place = placeOf(runnerName, b.project == null ? undefined : projectBySlug(b.project));
      const whyNot = (a: ThreadAgent) => {
        const o = defaults.agents.find((x) => x.agent === a);
        return (place === 'host' && o?.host ? o.host : o)?.unavailable ?? null;
      };
      // No agent named: the first of the default, Claude Code, Codex and OpenCode usable there (D4).
      const agent: ThreadAgent =
        b.agent ??
        [defaults.default_agent, ...MOCK_AGENTS].find((a) => whyNot(a) === null) ??
        defaults.default_agent;
      if (!AGENTS.includes(agent)) return invalid('/agent', 'Use claude, codex or opencode.');
      if (agent === 'codex' && !mockThreads.codexEnabled)
        return invalid('/agent', 'Codex is not enabled yet.', reason('agent_unavailable'));
      // No account, only refused ones, or no CLI here: refused, never queued forever (OS5b-1 D5).
      const why = whyNot(agent);
      if (why && why.code !== 'not_enabled' && why.code !== 'restricted_data')
        return problem(422, 'validation_failed', 'Invalid request', {
          detail: why.detail,
          errors: [{ pointer: '/agent', code: why.code, message: why.detail }],
        });
      const catalog = catalogFor(agent, place);
      const models = catalog.model_options.map((m) => m.id);
      const model =
        b.model ??
        (agent === 'opencode'
          ? opencodeDefault(catalog.model_options, catalog.default_model)
          : catalog.default_model);
      if (!models.includes(model)) return invalid('/model', 'That model is not available.');
      const refusal = modelRefusal(agent, model);
      if (refusal !== null) return invalid('/model', refusal);
      // The runner (OV4e): one the person may name, and not draining; absent: the default's.
      if (runnerName != null) {
        const named = mockThreads.runnerChoice.runners.find((r) => r.name === runnerName);
        if (!named) return invalid('/runner', 'That runner is not available to you.');
        if (named.state === 'draining')
          return invalid('/runner', `${named.name} is draining and takes no new threads.`);
      }
      const autonomy = b.autonomy ?? 'autonomous';
      if (!oneOf(autonomy, ['autonomous', 'ask', 'auto']))
        return invalid('/autonomy', 'Use autonomous, ask or auto.');
      if (agent === 'codex' && autonomy !== 'autonomous')
        return invalid('/autonomy', 'Codex does not support asking first.');
      if (agent === 'opencode' && autonomy !== 'autonomous')
        return invalid('/autonomy', 'OpenCode runs with full access only.');
      // The model's efforts and fast mode (TC4), checked as the server does.
      const option = catalog.model_options.find((m) => m.id === model);
      const effort = b.effort ?? null;
      if (effort !== null && !option?.efforts.includes(effort))
        return invalid('/effort', 'That model does not offer this effort.');
      const fast = b.fast === true;
      if (fast && !option?.fast) return invalid('/fast', 'This model has no fast mode.');
      if (fast && autonomy === 'auto')
        return invalid('/autonomy', 'Approve for me is not available with fast mode.');
      // Plan first (TC5): a model with plan mode, and a message to plan.
      if (b.plan_first === true) {
        if (!option?.plan_mode) return invalid('/plan_first', 'This model has no plan mode.');
        if (str(b.message).trim() === '')
          return invalid('/plan_first', 'Write the message to plan first.');
      }
      const size = b.size ?? defaults.sizes.find((s) => s.default)?.size ?? '4x16';
      if (!SIZES.includes(size)) return invalid('/size', 'Use 2x8, 4x16, 8x32 or 16x64.');
      if (size === '16x64' && !isAdmin(auth))
        return invalid('/size', 'Only admins can choose this size.');
      const hours = b.keep_awake_hours ?? null;
      if (hours !== null && (!Number.isInteger(hours) || hours < 1 || hours > 8))
        return invalid('/keep_awake_hours', 'Use 1 to 8 hours.');
      const channel = b.image_channel ?? 'stable';
      if (!oneOf(channel, ['stable', 'canary']))
        return invalid('/image_channel', 'Use stable or canary.');
      // The project (plan D3): live, and for a guest none yet (SV3 shares repos with guests).
      let project: Project | null = null;
      if (b.project != null) {
        project = projectBySlug(b.project) ?? null;
        if (!project) return invalid('/project', 'That project is not available.');
        if (project.archived_at)
          return invalid('/project', 'This project was archived.', reason('project_archived'));
        if (findMockUser(userId)?.role === 'guest')
          return invalid('/project', 'Guests cannot use this project.');
      }
      // The skillset (ADR-0094): the project's by default, the request's when it names some.
      const chosen = checkSkillNames(b.skills);
      if (chosen instanceof Response) return chosen;
      const names = chosen ?? project?.skills ?? [];
      const listBuiltins = b.include_builtins ?? project?.include_builtins ?? true;
      const branch = b.branch == null ? null : b.branch.trim();
      // A start branch (threads-composer E6): not with `branch`, and only on a runner whose guests
      // announced `start_from_v1`; a fixture without the list takes it.
      if (b.base_branch != null) {
        if (branch !== null)
          return invalid('/base_branch', 'Send either branch or base_branch, not both.');
        const { runners, instanceDefault, projectDefaults } = mockThreads.runnerChoice;
        const slugOf = project ? slugOfProject(project) : null;
        const resolved =
          runnerName ??
          (slugOf === null ? undefined : projectDefaults[slugOf]?.name) ??
          instanceDefault?.name;
        const capabilities = (
          runners.find((r) => r.name === resolved) as { guest_capabilities?: string[] } | undefined
        )?.guest_capabilities;
        if (capabilities !== undefined && !capabilities.includes('start_from_v1'))
          return invalid(
            '/base_branch',
            "This runner's machine image cannot start from a branch; rebuild the thread image.",
          );
      }
      if (branch !== null && !/^[A-Za-z0-9._/-]{1,200}$/.test(branch))
        return invalid('/branch', 'That branch name is not valid.');
      const contextRefs = b.context ?? [];
      const context: Thread['context'] = [];
      for (const [i, ref] of contextRefs.entries()) {
        const answer = await resolveRef(ref);
        if (!answer || answer.state === 'unavailable')
          return invalid(`/context/${String(i)}`, 'That entity is not available.');
        context.push({
          id: uuid('d200', mockThreads.nextNumber * 100 + i),
          entity: chipFromResolved(answer),
          note: '',
          added_by: userId,
          added_at: new Date().toISOString(),
        });
      }

      const number = mockThreads.nextNumber++;
      const key = `TH-${String(number)}`;
      const now = new Date().toISOString();
      const firstLine = (text: string): string => text.split('\n')[0]?.slice(0, 80) ?? text;
      const computedTitle =
        title !== ''
          ? title
          : message !== null
            ? firstLine(message)
            : (task?.title ?? (goal !== '' ? firstLine(goal) : 'New thread'));
      const states: Partial<Record<string, StepView['state']>> = {};
      const thread: Thread = {
        id: uuid('d100', number),
        key,
        version: 1,
        kind: 'interactive',
        title: computedTitle,
        status: 'queued',
        pill: 'queued',
        waiting_reason: null,
        pending_approvals: 0,
        queue_position: null,
        queue_estimate: null,
        agent,
        owner_id: userId,
        task,
        loop_run: null,
        result: null,
        failure: null,
        created_at: now,
        updated_at: now,
        finished_at: null,
        goal: goal !== '' ? goal : task ? `Work on ${task.ref}.` : '',
        model,
        effort,
        fast,
        model_controls: true,
        plan_mode: true,
        autonomy,
        driver: 'none',
        size,
        image_channel: channel,
        keep_awake_until:
          hours === null ? null : new Date(Date.now() + hours * 3_600_000).toISOString(),
        private: b.private === true,
        members: [{ user_id: userId, role: 'owner', added_at: now }],
        steps: stepViews(agent, states, 0).map((s) => ({
          ...s,
          started_at: null,
          finished_at: null,
        })),
        machine: null,
        bucket: null,
        project: project
          ? { id: project.id, name: project.name, slug: slugOfProject(project) }
          : null,
        repos: (project?.repos ?? []).map((r) => ({
          repo: r.repo,
          branch:
            branch ??
            `${task ? task.ref.toLowerCase() : `th-${String(number)}`}/${slug(computedTitle)}`,
          base_branch: r.base_branch,
          created_branch: branch === null,
        })),
        context: [
          ...(task
            ? [
                {
                  id: uuid('d200', number * 100 + 99),
                  entity: task,
                  note: '',
                  added_by: userId,
                  added_at: now,
                },
              ]
            : []),
          ...context,
        ],
        pull_requests: [],
        usage: { models: [], machine_seconds: 0 },
        sandbox: null,
        handover: null,
        created_by: userId,
        last_activity_at: now,
        capacity_resumes_at: null,
        harness: null,
        skills: [
          ...names.map((name) => ({
            name,
            version: liveSkills().find((k) => k.name === name)?.versions[0]?.version ?? 1,
            builtin: false,
          })),
          ...(listBuiltins
            ? builtinSummaries().map((k) => ({ name: k.name, version: null, builtin: true }))
            : []),
        ],
      };
      const rec: ThreadRecord = {
        thread,
        events: [],
        approvals: [],
        bucketId: null,
        deltaOffset: 1,
        turnOpen: false,
        queuedMessages: [],
        turn: 0,
      };
      mockThreads.threads.set(key, rec);
      seedStream(outputTopic(key), []);
      // Files to come (TC6): the first message waits for `first-input`.
      if (b.hold_first_input === true && message !== null) rec.heldDraft = goal;
      // Nothing to say: no first message, the first one the person sends titles the thread (D7).
      else if (goal !== '' || task !== null)
        append(rec, 'message.user', {
          text: goal !== '' ? goal : `Work on [[${task?.ref ?? ''}]].`,
          by: userId,
        });
      // A full, offline or never connected runner holds the thread queued (OV4e): unpinned, so a
      // continue on another runner moves it; the repositories stay the project's.
      const waits = waitingRunnerOf(runnerName, project);
      if (waits) {
        const repos = rec.thread.repos;
        waitingOnRunner(rec.thread, { runner: waits });
        rec.thread.repos = repos;
      } else admit(rec, 'provisioning');
      touch(rec);
      rec.thread.version = 1;
      changed(rec, 'created', 'created', request);
      if (!waits) pump(key);
      return threadResponse(rec, 201, { Location: `/api/v1/threads/${key}` });
    }),
  ),

  http.get('/api/v1/threads/:key', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    return threadResponse(rec);
  }),

  http.patch('/api/v1/threads/:key', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!manages(rec, auth)) return forbidden('Only the owner can change this thread.');
      const patch = body as ThreadPatch;
      const stale = precondition(request, rec, patch.expected_version);
      if (stale) return stale;
      if (!isOpen(rec.thread.status)) return conflict('ended', 'This thread has ended.');
      const t = rec.thread;
      if (patch.title !== undefined && patch.title !== null) {
        const title = patch.title.trim();
        if (title.length < 1 || title.length > 200)
          return invalid('/title', 'Use 1 to 200 characters.');
        t.title = title;
      }
      // The catalog of the thread's place, never the caller's accounts (OS5b-1 D5).
      const catalog = catalogFor(t.agent, t.runner?.kind === 'host' ? 'host' : 'remote');
      if (patch.model != null) {
        const models = catalog.model_options.map((m) => m.id);
        if (!models.includes(patch.model)) return invalid('/model', 'That model is not available.');
        // The running OpenCode agent holds only its vendor's key (D3b).
        if (t.agent === 'opencode' && vendorOf(patch.model) !== vendorOf(t.model))
          return invalid(
            '/model',
            'OpenCode cannot switch between Anthropic and OpenAI models in a thread. Start a new thread for the other model.',
          );
        t.model = patch.model;
        // A model without fast mode turns it off.
        if (!catalog.model_options.find((m) => m.id === t.model)?.fast) t.fast = false;
      }
      const option = catalog.model_options.find((m) => m.id === t.model);
      if (patch.effort === null) {
        // `null` returns to the model's default (ADR-0004 merge patch).
        t.effort = null;
      } else if (patch.effort !== undefined) {
        if (!option?.efforts.includes(patch.effort))
          return invalid('/effort', 'That model does not offer this effort.');
        t.effort = patch.effort;
      } else if (patch.model != null && t.effort != null && !option?.efforts.includes(t.effort)) {
        t.effort = null;
      }
      if (patch.fast != null) {
        if (patch.fast && !option?.fast) return invalid('/fast', 'This model has no fast mode.');
        t.fast = patch.fast;
      }
      if (patch.autonomy != null) {
        if (!oneOf(patch.autonomy, ['autonomous', 'ask', 'auto']))
          return invalid('/autonomy', 'Use autonomous, ask or auto.');
        if (t.agent === 'codex' && patch.autonomy !== 'autonomous')
          return invalid('/autonomy', 'Codex does not support asking first.');
        t.autonomy = patch.autonomy;
      }
      if (t.fast && t.autonomy === 'auto')
        return invalid('/autonomy', 'Approve for me is not available with fast mode.');
      if (patch.keep_awake_hours != null) {
        const hours = patch.keep_awake_hours;
        if (!Number.isInteger(hours) || hours < 0 || hours > 8)
          return invalid('/keep_awake_hours', 'Use 1 to 8 hours, or 0 to clear.');
        t.keep_awake_until =
          hours === 0 ? null : new Date(Date.now() + hours * 3_600_000).toISOString();
      }
      if (patch.private != null) t.private = patch.private;
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return threadResponse(rec);
    }),
  ),

  lifecycle('suspend', ['queued', 'idle', 'running'], (rec) => {
    if (rec.turnOpen) append(rec, 'turn.completed', { status: 'interrupted' });
    release(rec);
    rec.thread.status = 'suspended';
    rec.thread.waiting_reason = null;
    if (rec.thread.sandbox)
      rec.thread.sandbox = {
        ...rec.thread.sandbox,
        state: 'suspended_hot',
        desired_state: 'suspended',
      };
    system(rec, { code: 'suspended', text: 'Suspended' });
    return undefined;
  }),

  lifecycle('resume', ['suspended'], (rec) => {
    admit(rec, 'resuming');
    pump(rec.thread.key);
    return undefined;
  }),

  lifecycle('retry', ['failed'], (rec) => {
    rec.thread.failure = null;
    rec.thread.finished_at = null;
    rec.thread.steps = stepViews(rec.thread.agent, {}, 0).map((s) => ({
      ...s,
      started_at: null,
      finished_at: null,
      detail: null,
    }));
    admit(rec, 'provisioning');
    pump(rec.thread.key);
    return undefined;
  }),

  lifecycle('stop', ['queued', 'provisioning', 'idle', 'running', 'resuming'], (rec, { auth }) => {
    if (rec.turnOpen) append(rec, 'turn.completed', { status: 'interrupted' });
    release(rec);
    rec.thread.status = 'suspended';
    rec.thread.waiting_reason = null;
    if (rec.thread.sandbox)
      rec.thread.sandbox = {
        ...rec.thread.sandbox,
        state: 'suspended_hot',
        desired_state: 'suspended',
      };
    system(rec, { code: 'stopped', text: `Stopped by ${nameOf(auth.session.userId)}` });
    return undefined;
  }),

  lifecycle(
    'interrupt',
    ['running'],
    (rec) => {
      if (rec.turnOpen) {
        append(rec, 'turn.completed', { status: 'interrupted' });
        rec.turnOpen = false;
        afterTurn(rec);
      }
      rec.thread.status = 'idle';
      rec.thread.waiting_reason = 'reply';
      return undefined;
    },
    true,
  ),

  http.post('/api/v1/threads/:key\\:finish', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!manages(rec, auth)) return forbidden();
      const stale = precondition(request, rec);
      if (stale) return stale;
      const finish = body as FinishThread;
      const result = (finish.result ?? '').trim();
      if (result.length > 2000) return invalid('/result', 'Use at most 2,000 characters.');
      if (!['queued', 'idle', 'running', 'suspended'].includes(rec.thread.status))
        return conflict('invalid_state', 'This thread cannot be finished now.');
      if (rec.thread.sandbox?.dirty === true && finish.force !== true)
        return conflict('uncommitted_changes', 'This thread has uncommitted changes.');
      if (rec.turnOpen) append(rec, 'turn.completed', { status: 'interrupted' });
      release(rec);
      rec.thread.status = 'done';
      rec.thread.waiting_reason = null;
      rec.thread.result = result === '' ? 'Finished' : result;
      rec.thread.finished_at = new Date().toISOString();
      if (rec.thread.sandbox)
        rec.thread.sandbox = {
          ...rec.thread.sandbox,
          state: 'terminated',
          desired_state: 'finished',
        };
      system(rec, { code: 'finished', text: `Finished: ${rec.thread.result}` });
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return threadResponse(rec);
    }),
  ),

  http.post('/api/v1/threads/:key\\:continueOnRunner', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (roleIn(rec, auth.session.userId) !== 'owner')
        return forbidden('Only the owner can continue this thread on another runner.');
      const expected = expectedVersion(
        request,
        (body as { expected_version?: number }).expected_version,
      );
      if (expected instanceof Response) return expected;
      if (expected !== undefined && expected !== rec.thread.version)
        return problem(412, 'version_conflict', 'This thread changed since it was read', {
          current_version: rec.thread.version,
          current: toThread(rec),
        });
      const from = rec.thread.queue_runner;
      const why = rec.thread.queue_reason;
      if (rec.thread.status !== 'queued' || !why?.startsWith('runner_') || !from)
        return conflict('not_waiting_for_runner', 'This thread is not waiting for a runner.');
      const picked = str((body as { runner?: unknown }).runner);
      const target = mockThreads.runnerChoice.runners.find((r) => r.name === picked);
      if (!target) return invalid('/runner', 'That runner is not available.');
      if (target.state === 'draining')
        return invalid('/runner', `${target.name} is draining and takes no new threads.`);
      if (target.name === from.name)
        return invalid(
          '/runner',
          `The thread already waits for ${target.name}. Pick another runner.`,
        );
      const who = nameOf(auth.session.userId);
      type Wait = {
        reason: 'runner_busy' | 'runner_offline';
        runner: NonNullable<Thread['queue_runner']>;
      };
      const waitsFor = (r: RunnerOption): Wait | null =>
        r.state === 'online'
          ? null
          : {
              reason: r.state === 'full' ? 'runner_busy' : 'runner_offline',
              runner: {
                name: r.name,
                state: r.state,
                running: r.running,
                max_running: r.max_running ?? null,
                last_seen: r.state === 'never_seen' ? null : (r.last_seen ?? null),
              },
            };
      /** Puts a thread on the picked runner: queued behind it, or started now. */
      const place = (placed: ThreadRecord): void => {
        const wait = waitsFor(target);
        if (wait) {
          placed.thread.status = 'queued';
          placed.thread.queue_reason = wait.reason;
          placed.thread.queue_runner = wait.runner;
          return;
        }
        placed.thread.queue_reason = null;
        placed.thread.queue_runner = null;
        admit(placed, 'provisioning');
        pump(placed.thread.key);
      };
      const branch = rec.thread.repos[0]?.branch ?? null;
      if (!rec.thread.sandbox) {
        place(rec);
        system(rec, {
          code: 'moved',
          text: `Moved from ${from.name} to ${target.name} by ${who}. It had not started.`,
        });
        touch(rec);
        changed(rec, 'updated', 'updated', request);
        return HttpResponse.json(
          { outcome: 'moved', thread: toSummary(rec) },
          { headers: etag(rec.thread.version) },
        );
      }
      const number = mockThreads.nextNumber++;
      const key = `TH-${String(number)}`;
      const now = new Date().toISOString();
      const old = rec.thread;
      const created: Thread = {
        ...structuredClone(old),
        id: uuid('d100', number),
        key,
        version: 1,
        title: `${old.title} (continued)`,
        status: 'queued',
        waiting_reason: null,
        queue_position: null,
        queue_estimate: null,
        result: null,
        failure: null,
        created_at: now,
        updated_at: now,
        finished_at: null,
        driver: 'none',
        machine: null,
        bucket: null,
        sandbox: null,
        handover: null,
        pull_requests: [],
        usage: { models: [], machine_seconds: 0 },
        members: [{ user_id: old.owner_id, role: 'owner', added_at: now }],
        steps: stepViews(old.agent, {}, 0).map((s) => ({
          ...s,
          started_at: null,
          finished_at: null,
          detail: null,
        })),
        last_activity_at: now,
      };
      const next: ThreadRecord = {
        thread: created,
        events: [],
        approvals: [],
        bucketId: null,
        deltaOffset: 1,
        turnOpen: false,
        queuedMessages: [],
        turn: 0,
      };
      mockThreads.threads.set(key, next);
      seedStream(outputTopic(key), []);
      const start = branch
        ? `from branch \`${branch}\` where it was pushed, else from the base branch`
        : 'from the base branch';
      system(next, {
        code: 'continued',
        text: `Continued from ${old.key} on ${target.name} by ${who}, ${start}.`,
      });
      place(next);
      touch(next);
      next.thread.version = 1;
      changed(next, 'created', 'created', request);
      system(rec, { code: 'continued', text: `Continued as ${key} on ${target.name} by ${who}.` });
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return HttpResponse.json(
        { outcome: 'continued', thread: toSummary(next) },
        { headers: etag(next.thread.version) },
      );
    }),
  ),

  http.post('/api/v1/threads/:key\\:handover', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!manages(rec, auth)) return forbidden();
      const to = str(body['to']);
      if (!findMockUser(to) || to === rec.thread.owner_id)
        return invalid('/to', 'Choose another person.');
      if (!isOpen(rec.thread.status)) return conflict('ended', 'This thread has ended.');
      if (rec.thread.handover)
        return conflict('handover_pending', 'A handover is already pending.');
      rec.thread.handover = {
        id: uuid('d400', Number(rec.thread.key.slice(3))),
        from_user: rec.thread.owner_id,
        to_user: to,
        phase: 'requested',
        requested_at: new Date().toISOString(),
      };
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return threadResponse(rec);
    }),
  ),

  http.post('/api/v1/threads/:key\\:handoverAccept', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      const h = rec.thread.handover;
      if (!h || h.phase !== 'requested')
        return conflict('no_handover', 'There is no pending handover.');
      if (h.to_user !== auth.session.userId) return forbidden('Only the new owner can accept.');
      if (mockThreads.noEligibleSeat.has(h.to_user) || findMockUser(h.to_user)?.role === 'guest')
        return conflict('no_eligible_seat', 'You have no eligible account for this agent.');
      const previous = rec.thread.owner_id;
      rec.thread.owner_id = h.to_user;
      rec.thread.members = rec.thread.members
        .filter((m) => m.user_id !== h.to_user)
        .map((m) => (m.user_id === previous ? { ...m, role: 'collaborator' as const } : m));
      rec.thread.members.unshift({
        user_id: h.to_user,
        role: 'owner',
        added_at: new Date().toISOString(),
      });
      rec.thread.handover = null;
      system(rec, { code: 'handover', text: `Handed over to ${nameOf(h.to_user)}` });
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return threadResponse(rec);
    }),
  ),

  http.post('/api/v1/threads/:key\\:handoverDecline', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      const h = rec.thread.handover;
      if (!h || h.phase !== 'requested')
        return conflict('no_handover', 'There is no pending handover.');
      if (h.to_user !== auth.session.userId && !manages(rec, auth)) return forbidden();
      rec.thread.handover = null;
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return threadResponse(rec);
    }),
  ),

  http.post('/api/v1/threads/:key\\:switchDriver', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!talks(rec, auth)) return forbidden();
      const b = body as unknown as SwitchDriver;
      if (b.to !== 'chat' && b.to !== 'console') return invalid('/to', 'Use chat or console.');
      if (!['idle', 'running'].includes(rec.thread.status))
        return conflict('invalid_state', 'The thread is not running.');
      if (b.interrupt === true && rec.turnOpen) {
        append(rec, 'turn.completed', { status: 'interrupted' });
        rec.turnOpen = false;
        rec.thread.status = 'idle';
        rec.thread.waiting_reason = 'reply';
      }
      // A running turn is never cut: the switch waits for it, the last one wins, and one back to
      // the current driver cancels it (OS5c-3 D1).
      if (rec.turnOpen) {
        if (b.to === rec.thread.driver) rec.pendingDriver = undefined;
        else {
          rec.pendingDriver = b.to;
          system(rec, { code: 'driver.switch_requested', text: `Switching to the ${b.to}.` });
        }
      } else moveDriver(rec, b.to);
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.post('/api/v1/threads/:key\\:presence', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      mockThreads.presence.push({
        key: rec.thread.key,
        userId: auth.session.userId,
        at: new Date().toISOString(),
      });
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  /*
   * The console ticket (AG4): a viewer gets a read-only one, a participant an interactive one. The
   * gateway URL is a `.example` host nothing listens on, so under dev:mock the console shows its
   * own "connection lost" state with a Retry button; tests that need output use AG4's fake gateway.
   */
  http.post('/api/v1/threads/:key/console/ticket', ({ params, request }) =>
    write(request, { body: 'optional' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!['idle', 'running'].includes(rec.thread.status))
        return conflict('invalid_state', 'This thread has no running machine now.');
      const asked = (body as { mode?: unknown } | undefined)?.mode;
      const mode = talks(rec, auth) && asked !== 'read-only' ? 'interactive' : 'read-only';
      mockThreads.tickets.push({ key: rec.thread.key, userId: auth.session.userId, mode });
      const ticket: ConsoleTicketResponse = {
        ticket: `mock-ticket-${String(mockThreads.tickets.length)}`,
        url: 'wss://console.wrapt.example/console',
        expires_in: 60,
        mode,
      };
      return HttpResponse.json(ticket, { headers: noStore });
    }),
  ),

  http.get('/api/v1/threads/:key/events', async ({ params, request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    const query = listParams(request, ['from', 'after', 'limit', 'subagent']);
    if (query instanceof Response) return query;
    // AG6a G7: `from` is inclusive (default 1); `after` is exclusive and wins over `from`.
    const rawFrom = query.get('from');
    const from = rawFrom === null ? 1 : Number(rawFrom);
    const after = query.get('after') === null ? from - 1 : Number(query.get('after'));
    const rawLimit = query.get('limit');
    const limit = rawLimit === null ? 100 : Number(rawLimit);
    if (!Number.isInteger(from) || from < 0) return problem(400, 'invalid_query', 'Invalid from');
    if (!Number.isInteger(after) || after < 0)
      return problem(400, 'invalid_query', 'Invalid after');
    if (!Number.isInteger(limit) || limit < 1 || limit > 500)
      return problem(400, 'invalid_query', 'limit must be from 1 to 500');
    const subagent = query.get('subagent');
    // TC7: one subagent's transcript: what it produced and the two events of its own call.
    const scope = (e: ThreadEventV1): boolean =>
      subagent === null ||
      e.parent === subagent ||
      (e.parent === undefined &&
        (e.kind === 'tool.started' || e.kind === 'tool.completed') &&
        e.data.call_id === subagent);
    const rest = rec.events.filter((e) => e.seq > after && scope(e));
    const events = rest.slice(0, limit);
    const page: EventsPage = {
      events,
      head: rec.events.at(-1)?.seq ?? 0,
      ...(rest.length > limit && events.length > 0
        ? { next_from: (events.at(-1)?.seq ?? 0) + 1 }
        : {}),
    };
    return HttpResponse.json(page, { headers: noStore });
  }),

  http.get('/api/v1/threads/:key/blobs/:id', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    const id = String(params['id']).replace(/^blob:/, '');
    const text = mockThreads.blobs.get(id);
    return text === undefined
      ? notFound('Blob')
      : new HttpResponse(text, {
          headers: { 'Content-Type': 'text/plain; charset=utf-8', ...noStore },
        });
  }),

  http.post('/api/v1/threads/:key/messages', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!talks(rec, auth)) return forbidden('You are a viewer of this thread.');
      const b = body as unknown as SendMessage;
      const text = str(b.text).trim();
      if (text === '') return invalid('/text', 'Write a message.');
      if (text.length > 50_000) return invalid('/text', 'Use at most 50,000 characters.');
      if (rec.heldDraft !== undefined)
        return conflict('invalid_state', 'The first message is still being prepared.');
      if (!['idle', 'running'].includes(rec.thread.status))
        return conflict('invalid_state', 'This thread is not accepting messages now.');
      if (b.interrupt === true && rec.turnOpen) {
        append(rec, 'turn.completed', { status: 'interrupted' });
        rec.turnOpen = false;
        rec.queuedMessages = [];
      }
      if (
        b.plan === true &&
        !FIXTURE_MODEL_OPTIONS[rec.thread.agent].find((m) => m.id === rec.thread.model)?.plan_mode
      )
        return invalid('/plan', 'This model has no plan mode.');
      const files = messageFiles(rec, b.attachments);
      if (files instanceof Response) return files;
      const origin = rec.thread.driver === 'console' ? 'console' : 'chat';
      // A reply while a plan waits is the plan's *Keep planning* note (the real driver does the
      // same): it resolves the plan as deny with the text, and starts no turn.
      const pendingPlan =
        b.interrupt === true
          ? undefined
          : rec.approvals.find((v) => v.kind === 'plan' && v.status === 'pending');
      const event = append(
        rec,
        'message.user',
        {
          text,
          by: auth.session.userId,
          ...(b.plan === true ? { plan: true } : {}),
          ...(files.length > 0 ? { attachments: files } : {}),
        },
        origin,
      );
      if (pendingPlan) {
        // As the server stores it: the message first, then the driver's resolution, which names no
        // person.
        pendingPlan.status = 'resolved';
        pendingPlan.decision = 'deny';
        pendingPlan.decided_at = new Date().toISOString();
        pendingPlan.message = text;
        append(rec, 'approval.resolved', {
          approval_id: pendingPlan.id,
          decision: 'deny',
          message: text,
        });
        rec.thread.pending_approvals = pendingOf(rec);
        touch(rec);
        changed(rec, 'updated', 'updated', request);
        const posted: MessagePosted = { seq: event.seq, queued: false };
        return HttpResponse.json(posted, { status: 201 });
      }
      if (rec.turnOpen) rec.queuedMessages.push(event.seq);
      else {
        rec.thread.status = 'running';
        rec.thread.waiting_reason = null;
        rec.turn += 1;
        rec.turnOpen = true;
        append(rec, 'turn.started', { by: auth.session.userId });
      }
      // Plan first: the agent plans at once and asks to start; the turn stays open meanwhile.
      if (b.plan === true) {
        const id = `plan-${String(rec.approvals.length + 1)}`;
        const requested = append(rec, 'approval.requested', {
          approval_id: id,
          kind: 'plan',
          details: {
            plan_md: `## Plan\n\nYou asked: ${text}\n\n1. Read the files involved.\n2. Make the change in small steps.\n3. Run the checks and report back.\n\nNothing changes until you approve.`,
          },
        });
        rec.approvals.push({
          id,
          kind: 'plan',
          tool: null,
          request: (requested.data as { details: unknown }).details,
          status: 'pending',
          decision: null,
          decided_by: null,
          decided_at: null,
          message: null,
          requested_at: requested.at,
        });
        rec.thread.pending_approvals = pendingOf(rec);
      }
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      if (mockThreads.autoplay && b.plan !== true) playMockTurn(rec.thread.key, { delayed: true });
      const posted: MessagePosted = { seq: event.seq, queued: rec.thread.driver === 'console' };
      return HttpResponse.json(posted, { status: 201 });
    }),
  ),

  http.post('/api/v1/threads/:key/messages/:seq\\:resend', ({ params, request }) =>
    write(request, {}, ({ auth }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!talks(rec, auth)) return forbidden('You are a viewer of this thread.');
      const seq = Number(params['seq']);
      const message = rec.events.find((e) => e.kind === 'message.user' && e.seq === seq);
      if (message?.kind !== 'message.user') return notFound('Message');
      const lost = rec.events.some(
        (e) =>
          e.kind === 'system' && e.data.code === 'message.undelivered' && e.data.message === seq,
      );
      const resent = rec.events.some((e) => e.kind === 'message.user' && e.data.resend_of === seq);
      if (!lost || resent || !['idle', 'running', 'suspended'].includes(rec.thread.status))
        return conflict('invalid_state', 'This message was already sent again.');
      const event = append(rec, 'message.user', {
        ...message.data,
        by: auth.session.userId,
        resend_of: seq,
      });
      if (rec.turnOpen) rec.queuedMessages.push(event.seq);
      else {
        rec.thread.status = 'running';
        rec.turn += 1;
        rec.turnOpen = true;
        append(rec, 'turn.started', { by: auth.session.userId });
      }
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      if (mockThreads.autoplay) playMockTurn(rec.thread.key, { delayed: true });
      const posted: MessagePosted = { seq: event.seq, queued: false };
      return HttpResponse.json(posted, { status: 201 });
    }),
  ),

  // The held first message of a new thread with files (TC6), released with the uploaded files.
  http.post('/api/v1/threads/:key/first-input', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!talks(rec, auth)) return forbidden('You are a viewer of this thread.');
      const draft = rec.heldDraft;
      if (draft === undefined)
        return conflict('invalid_state', 'The first message was already sent.');
      const files = messageFiles(rec, (body as { attachments?: unknown }).attachments);
      if (files instanceof Response) return files;
      delete rec.heldDraft;
      const event = append(rec, 'message.user', {
        text: draft,
        by: auth.session.userId,
        ...(files.length > 0 ? { attachments: files } : {}),
      });
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      const posted: MessagePosted = { seq: event.seq, queued: false };
      return HttpResponse.json(posted);
    }),
  ),

  http.get('/api/v1/threads/:key/approvals', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    return HttpResponse.json(rec.approvals, { headers: noStore });
  }),

  http.post('/api/v1/threads/:key/approvals/:id\\:resolve', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!talks(rec, auth)) return forbidden('You are a viewer of this thread.');
      const view = rec.approvals.find((a) => a.id === String(params['id']));
      if (!view) return notFound('Approval');
      const b = body as unknown as ResolveApproval;
      if (!['allow_once', 'allow_thread', 'deny'].includes(str(b.decision)))
        return invalid('/decision', 'Use allow_once, allow_thread or deny.');
      if (view.kind === 'plan' && b.decision === 'allow_thread')
        return invalid('/decision', 'A plan is approved once: use allow_once or deny.');
      if (view.status !== 'pending')
        return conflict('already_resolved', 'This request was already answered.');
      view.status = 'resolved';
      view.decision = b.decision;
      view.decided_by = auth.session.userId;
      view.decided_at = new Date().toISOString();
      view.message = b.message ?? null;
      append(rec, 'approval.resolved', {
        approval_id: view.id,
        decision: b.decision,
        by: auth.session.userId,
        ...(b.message ? { message: b.message } : {}),
      });
      if (
        !rec.approvals.some((a) => a.status === 'pending') &&
        rec.thread.waiting_reason === 'approval'
      ) {
        rec.thread.status = 'running';
        rec.thread.waiting_reason = null;
        if (!rec.turnOpen) {
          rec.turn += 1;
          rec.turnOpen = true;
          append(rec, 'turn.started', {});
        }
      }
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return HttpResponse.json(view);
    }),
  ),

  http.get('/api/v1/threads/:key/previews', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    const items = [...(mockThreads.previews.get(rec.thread.key) ?? [])].sort(
      (a, b) => a.port - b.port,
    );
    const list: ConsolePreviewList = { items };
    return HttpResponse.json(list, { headers: noStore });
  }),

  http.get('/api/v1/threads/:key/prs', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    return HttpResponse.json(rec.thread.pull_requests, { headers: noStore });
  }),

  http.post('/api/v1/threads/:key/prs', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!drives(rec, auth)) return forbidden();
      const b = body as unknown as AddPrLink;
      if (!rec.thread.repos.some((r) => r.repo === b.repo))
        return invalid('/repo', 'That repository is not part of this thread.');
      if (!Number.isInteger(b.number) || b.number < 1)
        return invalid('/number', 'Use a pull request number.');
      if (!/^https:\/\//.test(str(b.url))) return invalid('/url', 'Use an https URL.');
      const pr = {
        id: uuid(
          'd300',
          rec.thread.pull_requests.length + 100 + Number(rec.thread.key.slice(3)) * 10,
        ),
        repo: b.repo,
        number: b.number,
        url: b.url,
        head_branch: b.head_branch ?? null,
        state: 'open' as const,
        draft: false,
        status: 'open' as const,
        checks: { total: 0, failed: 0, pending: 0 },
        base_ref: null,
      };
      rec.thread.pull_requests.push(pr);
      system(rec, {
        code: 'pr.linked',
        text: 'Pull request linked',
        repo: pr.repo,
        number: pr.number,
        url: pr.url,
        state: 'open',
      });
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return HttpResponse.json(pr, { status: 201 });
    }),
  ),

  http.get('/api/v1/threads/:key/members', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    return HttpResponse.json(rec.thread.members, { headers: noStore });
  }),

  http.post('/api/v1/threads/:key/members', ({ params, request }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!manages(rec, auth)) return forbidden('Only the owner can add people.');
      const b = body as unknown as AddMember;
      if (!findMockUser(str(b.user_id))) return invalid('/user_id', 'Choose a person.');
      if (b.role !== 'collaborator' && b.role !== 'viewer')
        return invalid('/role', 'Use collaborator or viewer.');
      if (rec.thread.owner_id === b.user_id)
        return conflict('owner', 'The owner is already a member.');
      const existing = rec.thread.members.find((m) => m.user_id === b.user_id);
      if (existing) existing.role = b.role;
      else
        rec.thread.members.push({
          user_id: b.user_id,
          role: b.role,
          added_at: new Date().toISOString(),
        });
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return HttpResponse.json(rec.thread.members);
    }),
  ),

  http.delete('/api/v1/threads/:key/members/:user_id', ({ params, request }) =>
    write(request, { body: 'none' }, ({ auth }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!manages(rec, auth)) return forbidden('Only the owner can remove people.');
      const userId = String(params['user_id']);
      if (rec.thread.owner_id === userId) return conflict('owner', 'The owner cannot be removed.');
      const before = rec.thread.members.length;
      rec.thread.members = rec.thread.members.filter((m) => m.user_id !== userId);
      if (rec.thread.members.length === before) return notFound('Member');
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return new HttpResponse(null, { status: 204 });
    }),
  ),

  http.get('/api/v1/threads/:key/context', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const rec = find(String(params['key']), auth);
    if (rec instanceof Response) return rec;
    return HttpResponse.json(rec.thread.context, { headers: noStore });
  }),

  http.post('/api/v1/threads/:key/context', ({ params, request }) =>
    write(request, { body: 'required' }, async ({ auth, body }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!drives(rec, auth)) return forbidden();
      const b = body as unknown as AddContext;
      const note = str(b.note);
      if (note.length > 1000) return invalid('/note', 'Use at most 1,000 characters.');
      const answer = await resolveRef(str(b.ref));
      if (!answer || answer.state === 'unavailable')
        return invalid('/ref', 'That entity is not available.');
      const entry = {
        id: uuid('d200', rec.thread.context.length + 1000 + Number(rec.thread.key.slice(3)) * 10),
        entity: chipFromResolved(answer),
        note,
        added_by: auth.session.userId,
        added_at: new Date().toISOString(),
      };
      rec.thread.context.push(entry);
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return HttpResponse.json(entry, { status: 201 });
    }),
  ),

  http.delete('/api/v1/threads/:key/context/:id', ({ params, request }) =>
    write(request, { body: 'none' }, ({ auth }) => {
      const rec = find(String(params['key']), auth);
      if (rec instanceof Response) return rec;
      if (!drives(rec, auth)) return forbidden();
      const before = rec.thread.context.length;
      rec.thread.context = rec.thread.context.filter((c) => c.id !== String(params['id']));
      if (rec.thread.context.length === before) return notFound('Context');
      touch(rec);
      changed(rec, 'updated', 'updated', request);
      return new HttpResponse(null, { status: 204 });
    }),
  ),
];

/** Everyone the mock knows, for tests that name people. */
export const MOCK_THREAD_PEOPLE = MOCK_USERS.map((u) => u.user.id);
