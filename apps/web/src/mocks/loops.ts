import type { ResolvedRefDto } from '@wrapt/api-client/platform';
import { delay, http, HttpResponse, type HttpHandler } from 'msw';
import {
  FIXTURE_LOOPS,
  FIXTURE_PLUGIN_TOOLS,
  FIXTURE_TEMPLATES,
  minutesBeforeNow,
  type FixtureLoop,
} from './loops-fixtures';
import {
  digestOf,
  nextFires,
  normaliseDefinition,
  parseCron,
  validZone,
  type DefinitionProblem,
  type TemplateRules,
} from './loops-engine';
import { findMockUser, MOCK_USERS } from './fixtures';
import {
  authenticate,
  authenticateUnsafe,
  decodeCursor,
  encodeCursor,
  etag,
  idempotencyStore,
  listParams,
  problem,
  roleOf,
  type Authed,
} from './http';
import { commitChange, emitNotify } from './realtime';
import { mockState } from './state';

/**
 * `/api/v1/loops*` and `/api/v1/loop-templates` for `pnpm dev:mock` and the tests (AG7b D15): the
 * contract of AG7a as built, with its rules: 422 pointers for definitions, 409 `reason`s, 412 on a
 * stale `If-Match`, `Idempotency-Key` replays, 403 `not_owner`, run content only for the owner at
 * the time the run started, 7-day stats, and `loops.*` realtime frames. Fictional data.
 *
 * Test toggles live on `mockLoops`; `resetMockLoops()` restores the fixtures and clears them. Time
 * does not run in tests: `advanceMockRun` and `finishMockRun` step a run; `mockLoops.autoplay`
 * (on in `dev:mock` only) walks started runs to the end on a timer.
 */

export type RunStatus =
  | 'queued'
  | 'running'
  | 'succeeded'
  | 'needs_review'
  | 'failed'
  | 'skipped'
  | 'cancelled'
  | 'timed_out'
  | 'test';
const FINAL: readonly RunStatus[] = [
  'succeeded',
  'needs_review',
  'failed',
  'skipped',
  'cancelled',
  'timed_out',
  'test',
];
const isFinal = (s: RunStatus): boolean => FINAL.includes(s);

type Json = Record<string, unknown>;

export interface OutputRecord {
  id: string;
  kind: string;
  tool: string | null;
  target_ref: string | null;
  proposal_ref: string | null;
  confidence: number | null;
  /** The state Loops stored; a pending one follows the proposal after `feedbackDelayMs`. */
  state: string;
  preview: unknown;
  created_at: string;
}

export interface LogRecord {
  seq: number;
  at: string;
  kind: string;
  payload: unknown;
}

export interface RunRecord {
  id: string;
  number: number;
  version: number;
  mode: 'normal' | 'test';
  trigger_kind: 'cron' | 'manual';
  trigger_key: string;
  status: RunStatus;
  skip_reason: string | null;
  queued_at: string;
  started_at: string | null;
  finished_at: string | null;
  summary: string | null;
  result: unknown;
  error_class: string | null;
  error_message: string | null;
  thread_ref: string | null;
  attempt: number;
  tool_calls: number;
  proposals: number;
  task_creates: number;
  writes: number;
  turns: number;
  usage: Json;
  /** Who can read the run's content: the owner when it started; nobody for a run that never did. */
  contentOwner: string | null;
  outputs: OutputRecord[];
  events: LogRecord[];
}

export interface VersionRecord {
  version: number;
  state: 'draft' | 'published' | 'superseded';
  definition: Json;
  created_at: string;
  created_by: string;
  published_at: string | null;
  published_by: string | null;
}

export interface LoopRecord {
  id: string;
  number: number;
  key: string;
  name: string;
  ownerId: string;
  status: 'draft' | 'active' | 'paused' | 'archived';
  task_ref: string | null;
  version: number;
  created_at: string;
  created_by: string;
  updated_at: string;
  updated_by: string;
  paused: {
    reason: string | null;
    cause: string;
    paused_at: string;
    cancel_running: boolean;
  } | null;
  consecutive_failures: number;
  archived_at: string | null;
  current: number | null;
  draft: number | null;
  versions: VersionRecord[];
  runs: RunRecord[];
  nextRun: number;
}

export interface LoopsRequestLog {
  method: string;
  path: string;
  idempotencyKey: string | null;
  ifMatch: string | null;
  body: unknown;
}

export interface MockLoops {
  loops: Map<string, LoopRecord>;
  nextNumber: number;
  /** Fail the next `times` writes with `status`. */
  failWrites: { status: number; times: number; detail?: string } | undefined;
  /** Hold every response for this long (ms). */
  delayMs: number;
  /** Writes received, in order. */
  writes: LoopsRequestLog[];
  /** Walk started runs to the end on a timer (`dev:mock`; off in tests). */
  autoplay: boolean;
  /** How long Loops' feedback lags behind a proposal's decision (ms), for the output states. */
  feedbackDelayMs: number;
  /** Whether the AI service is configured, which the `agent` class needs. */
  agentAvailable: boolean;
  /** The clock. */
  now: () => number;
}

const uuid = (block: string, n: number): string =>
  `0198f0c0-${block}-7000-8000-${String(n).padStart(12, '0')}`;
const OWNERS = {
  maya: MOCK_USERS[0]?.user.id ?? '',
  tom: MOCK_USERS[1]?.user.id ?? '',
  ines: MOCK_USERS[3]?.user.id ?? '',
  omar: MOCK_USERS[4]?.user.id ?? '',
  lena: MOCK_USERS[5]?.user.id ?? '',
} as const;
const DAY_MS = 86_400_000;
const WEEK_MS = 7 * DAY_MS;

const TEMPLATES: readonly TemplateRules[] = FIXTURE_TEMPLATES.map((t) => ({
  id: t.id,
  rev: t.rev,
  description: t.description,
  class: t.class,
  trigger: {
    cron: t.trigger.cron,
    timezone: t.trigger.timezone,
    ...(t.trigger.precondition ? { precondition: t.trigger.precondition } : {}),
  },
  reads: t.reads,
  writes: t.writes,
  output: t.output,
  task_mode: t.task_mode,
  inputs: t.inputs,
}));

export const mockLoops: MockLoops = {
  loops: new Map(),
  nextNumber: 1,
  failWrites: undefined,
  delayMs: 0,
  writes: [],
  autoplay: false,
  feedbackDelayMs: 0,
  agentAvailable: true,
  now: () => Date.now(),
};

/** What the Loops mock reads of a review proposal (the review mock registers its own store). */
export interface LoopProposalView {
  state: string;
  test: boolean;
  class: string;
  confidence?: number | null;
  reviewers: string[];
  updated_at: string;
  decision?: { at: string } | null;
}

/** Where proposals are read from; `review.ts` sets it, so this file does not import it. */
export const loopProposals: { lookup: (ref: string) => LoopProposalView | undefined } = {
  lookup: () => undefined,
};

const str = (v: unknown, fallback = ''): string => (typeof v === 'string' ? v : fallback);

const store = idempotencyStore();
let timers: ReturnType<typeof setTimeout>[] = [];

const iso = (ms: number): string => new Date(ms).toISOString();

// ---------------------------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------------------------

function fixtureDefinition(f: FixtureLoop): Json {
  const template = f.template
    ? TEMPLATES.find((t) => `${t.id}@${String(t.rev)}` === f.template)
    : undefined;
  const result = normaliseDefinition(
    {
      instructions: f.instructions,
      class: f.class,
      ...(template ? { template: template.id } : {}),
      triggers: f.cron
        ? [{ kind: 'cron', cron: f.cron[0], timezone: f.cron[1] }]
        : [{ kind: 'manual' }],
      reads: f.reads,
      writes: f.writes,
      output: f.output,
      task_mode: 'suggest',
    },
    { templates: TEMPLATES, admin: true },
  );
  if ('problems' in result)
    throw new Error(`fixture ${f.name}: ${JSON.stringify(result.problems)}`);
  return result.definition;
}

function fixtureRun(
  loop: LoopRecord,
  f: FixtureLoop,
  number: number,
  queuedMs: number,
  spec: {
    status: RunStatus;
    summary: string | null;
    took: number;
    tokens?: number | undefined;
    thread?: string;
    errorClass?: string;
    errorMessage?: string;
    outputs?: {
      kind: string;
      tool: string | null;
      target?: string;
      proposal?: string;
      confidence?: number;
      state: string;
    }[];
  },
): RunRecord {
  const startedMs = queuedMs + 2000;
  const finishedMs = startedMs + spec.took * 1000;
  const tokens = spec.tokens ?? 4000;
  const run = blankRun(loop, number, 'normal', 'cron', iso(queuedMs));
  Object.assign(run, {
    version: loop.current ?? 1,
    status: spec.status,
    started_at: iso(startedMs),
    finished_at: iso(finishedMs),
    summary: spec.summary,
    error_class: spec.errorClass ?? null,
    error_message: spec.errorMessage ?? null,
    thread_ref: spec.thread ?? null,
    tool_calls: spec.status === 'failed' ? 2 : 8,
    proposals: spec.outputs?.filter((o) => o.proposal).length ?? 0,
    writes: spec.outputs?.filter((o) => o.state === 'applied').length ?? 0,
    turns: 6,
    usage: { input_tokens: Math.round(tokens * 0.8), output_tokens: Math.round(tokens * 0.2) },
    contentOwner: loop.ownerId,
    trigger_key: `cron:${iso(queuedMs)}`,
  });
  if (spec.status === 'running') run.finished_at = null;
  run.outputs = (spec.outputs ?? []).map((o, i) => ({
    id: uuid('5000', loop.number * 1000 + number * 10 + i),
    kind: o.kind,
    tool: o.tool,
    target_ref: o.target ?? null,
    proposal_ref: o.proposal ?? null,
    confidence: o.confidence ?? null,
    state: o.state,
    preview: null,
    created_at: iso(finishedMs - 1000),
  }));
  run.events = eventsFor(run, f.class, loop);
  return run;
}

function buildLoops(): Map<string, LoopRecord> {
  const now = mockLoops.now();
  const out = new Map<string, LoopRecord>();
  for (const f of FIXTURE_LOOPS) {
    const owner = OWNERS[f.owner];
    const created = iso(now - f.createdDaysAgo * DAY_MS);
    const definition = fixtureDefinition(f);
    const published = f.status !== 'draft';
    const loop: LoopRecord = {
      id: uuid('4000', f.number),
      number: f.number,
      key: `L-${String(f.number)}`,
      name: f.name,
      ownerId: owner,
      status: f.status,
      task_ref: f.task ?? null,
      version: 3,
      created_at: created,
      created_by: owner,
      updated_at: created,
      updated_by: owner,
      paused: null,
      consecutive_failures: 0,
      archived_at: null,
      current: published ? 1 : null,
      draft: published ? null : 1,
      versions: [
        {
          version: 1,
          state: published ? 'published' : 'draft',
          definition,
          created_at: created,
          created_by: owner,
          published_at: published ? created : null,
          published_by: published ? owner : null,
        },
      ],
      runs: [],
      nextRun: 1,
    };
    if (f.paused) {
      const at = minutesBeforeNow(f.paused.at);
      loop.paused = {
        reason: f.paused.reason,
        cause: 'manual',
        paused_at: iso(now - at * 60_000),
        cancel_running: false,
      };
      loop.updated_at = loop.paused.paused_at;
      loop.updated_by = owner;
    }
    // Runs, oldest first: the fillers (six hours apart, before the list's oldest), then the list reversed.
    const specs = [...f.runs].reverse();
    const fillers = f.filler?.count ?? 0;
    const oldestAt = f.runs.at(-1)?.at;
    const base = oldestAt ? now - minutesBeforeNow(oldestAt) * 60_000 : now;
    const numbered: { at: number; spec: Parameters<typeof fixtureRun>[4] }[] = [];
    for (let i = fillers; i >= 1; i--) {
      numbered.push({
        at: base - i * 6 * 3_600_000,
        spec: {
          status: 'succeeded',
          summary: 'Routine run',
          took: f.filler?.took ?? 120,
          tokens: f.filler?.tokens,
        },
      });
    }
    for (const s of specs) numbered.push({ at: now - minutesBeforeNow(s.at) * 60_000, spec: s });
    numbered.forEach((n, i) => {
      loop.runs.push(fixtureRun(loop, f, i + 1, n.at, n.spec));
    });
    loop.nextRun = loop.runs.length + 1;
    out.set(loop.key, loop);
  }
  return out;
}

function initial(): Pick<MockLoops, 'loops' | 'nextNumber'> {
  const loops = buildLoops();
  return { loops, nextNumber: FIXTURE_LOOPS.length + 1 };
}

/**
 * Home's HL4 day (`wrapt.mock.homeDay`, plan E10): L-7 "Experiment watch" has a run in progress,
 * so Live now shows one loop. Idempotent; `resetMockLoops()` drops it.
 */
export function seedMockHomeDayLoops(): void {
  const loop = mockLoops.loops.get('L-7');
  const fixture = FIXTURE_LOOPS.find((f) => f.number === 7);
  if (!loop || !fixture) return;
  if (loop.runs.some((r) => r.status === 'running' || r.status === 'queued')) return;
  const at = mockLoops.now() - minutesBeforeNow('2026-10-20T13:10') * 60_000;
  const run = fixtureRun(loop, fixture, loop.runs.length + 1, at, {
    status: 'running',
    summary: null,
    took: 0,
    tokens: 600,
  });
  loop.runs.push(run);
  loop.nextRun = loop.runs.length + 1;
}

export function resetMockLoops(): void {
  for (const t of timers) clearTimeout(t);
  timers = [];
  Object.assign(mockLoops, initial());
  mockLoops.failWrites = undefined;
  mockLoops.delayMs = 0;
  mockLoops.writes = [];
  mockLoops.autoplay = false;
  mockLoops.feedbackDelayMs = 0;
  mockLoops.agentAvailable = true;
  mockLoops.now = () => Date.now();
  store.clear();
}
resetMockLoops();

// ---------------------------------------------------------------------------------------------
// Runs, logs
// ---------------------------------------------------------------------------------------------

function blankRun(
  loop: LoopRecord,
  number: number,
  mode: 'normal' | 'test',
  trigger: 'cron' | 'manual',
  queuedAt: string,
): RunRecord {
  return {
    id: uuid('6000', loop.number * 1000 + number),
    number,
    version: loop.current ?? loop.draft ?? 1,
    mode,
    trigger_kind: trigger,
    trigger_key: `${trigger}:${queuedAt}`,
    status: 'queued',
    skip_reason: null,
    queued_at: queuedAt,
    started_at: null,
    finished_at: null,
    summary: null,
    result: null,
    error_class: null,
    error_message: null,
    thread_ref: null,
    attempt: 1,
    tool_calls: 0,
    proposals: 0,
    task_creates: 0,
    writes: 0,
    turns: 0,
    usage: {},
    contentOwner: null,
    outputs: [],
    events: [],
  };
}

function eventsFor(run: RunRecord, cls: string, loop: LoopRecord): LogRecord[] {
  const events: LogRecord[] = [];
  const started = Date.parse(run.started_at ?? run.queued_at);
  const finished = Date.parse(run.finished_at ?? run.started_at ?? run.queued_at);
  const add = (offset: number, kind: string, payload: unknown): void => {
    events.push({
      seq: events.length + 1,
      at: iso(Math.min(finished, started + offset)),
      kind,
      payload,
    });
  };
  add(0, 'status', { status: 'running' });
  const definition = loop.versions.find((v) => v.version === run.version)?.definition ?? {};
  // A loop reads every module its owner can; the log shows the modules it writes to, else two.
  const written = [
    ...new Set(((definition['writes'] as string[] | undefined) ?? []).map((w) => w.split('.')[0])),
  ].filter((m): m is string => m !== undefined);
  const reads = written.length > 0 ? written : ['tasks', 'notes'];
  if (cls === 'workflow') {
    add(1000, 'digest', { tasks_read: 12, notes_read: 7, restricted: 0 });
  } else if (cls === 'sandbox') {
    add(1000, 'host.started', { thread: run.thread_ref ?? 'TH-1' });
  } else {
    reads.slice(0, 2).forEach((m, i) => {
      add(2000 + i * 3000, 'tool.call', {
        tool: `${m}.search`,
        wire_name: `${m}_search`,
        access: 'read',
        effect: 'read',
        replayed: false,
        args: { query: 'recent changes' },
      });
      add(2500 + i * 3000, 'tool.result', {
        tool: `${m}.search`,
        effect: 'read',
        outcome: 'ok',
        value: { count: 4 + i },
      });
    });
    add(8000, 'message.agent', { text: 'I read what changed and I am preparing the result.' });
  }
  for (const o of run.outputs) {
    add(9000, 'output', {
      kind: o.kind,
      tool: o.tool,
      state: o.state,
      target_ref: o.target_ref,
      proposal_ref: o.proposal_ref,
    });
  }
  if (run.status === 'failed' || run.status === 'timed_out') {
    add(9500, 'retry', {
      step: 'agent',
      class: run.error_class ?? 'executor_error',
      attempt: 1,
      resume_at: iso(started + 12_000),
    });
  }
  if (isFinal(run.status)) {
    add(10_000, 'status', { status: run.status, error_class: run.error_class });
  }
  return events;
}

function lastNormal(loop: LoopRecord): RunRecord | undefined {
  return [...loop.runs]
    .reverse()
    .find((r) => r.mode === 'normal' && r.status !== 'skipped' && isFinal(r.status));
}

function stats(loop: LoopRecord) {
  const since = mockLoops.now() - WEEK_MS;
  const inWindow = loop.runs.filter(
    (r) =>
      r.mode === 'normal' &&
      r.status !== 'skipped' &&
      r.started_at !== null &&
      Date.parse(r.started_at) >= since,
  );
  const finished = inWindow.filter((r) => isFinal(r.status));
  const durations = finished
    .filter((r) => r.finished_at !== null && r.started_at !== null)
    .map((r) => Date.parse(r.finished_at ?? '') - Date.parse(r.started_at ?? ''))
    .sort((a, b) => a - b);
  const mid = durations.length / 2;
  const median =
    durations.length === 0
      ? null
      : durations.length % 2 === 1
        ? (durations[Math.floor(mid)] ?? 0)
        : Math.round(((durations[mid - 1] ?? 0) + (durations[mid] ?? 0)) / 2);
  const tokens = inWindow.reduce((sum, r) => {
    const u = r.usage as { input_tokens?: number; output_tokens?: number };
    return sum + (u.input_tokens ?? 0) + (u.output_tokens ?? 0);
  }, 0);
  return {
    runs: inWindow.length,
    finished: finished.length,
    succeeded: finished.filter((r) => r.status === 'succeeded' || r.status === 'needs_review')
      .length,
    median_duration_ms: median,
    tokens,
  };
}

/** The state of an output as Loops shows it: a decided proposal is followed after the lag. */
function outputState(o: OutputRecord): string {
  if (o.state !== 'pending' || o.proposal_ref === null) return o.state;
  const p = loopProposals.lookup(o.proposal_ref);
  if (!p || p.state === 'pending') return o.state;
  const decidedAt = Date.parse(p.decision?.at ?? p.updated_at);
  if (mockLoops.now() - decidedAt < mockLoops.feedbackDelayMs) return 'pending';
  switch (p.state) {
    case 'rejected':
      return 'rejected';
    case 'expired':
      return 'expired';
    case 'withdrawn':
      return 'withdrawn';
    case 'failed':
      return 'failed';
    default:
      return 'accepted';
  }
}

const pendingReviews = (loop: LoopRecord): number =>
  loop.runs.reduce((n, r) => n + r.outputs.filter((o) => outputState(o) === 'pending').length, 0);

// ---------------------------------------------------------------------------------------------
// Loops as DTOs
// ---------------------------------------------------------------------------------------------

const attribution = (userId: string) => ({
  user_id: userId,
  via: { type: 'user', user_id: userId },
});
const versionOf = (loop: LoopRecord, n: number | null): VersionRecord | undefined =>
  n === null ? undefined : loop.versions.find((v) => v.version === n);
const shownVersion = (loop: LoopRecord): VersionRecord | undefined =>
  versionOf(loop, loop.current) ?? versionOf(loop, loop.draft);
const triggersOf = (v: VersionRecord | undefined): Json[] =>
  ((v?.definition['triggers'] as Json[] | undefined) ?? []).filter((t) => t['kind'] === 'cron');

function toLoop(loop: LoopRecord) {
  const last = lastNormal(loop);
  const v = shownVersion(loop);
  return {
    id: loop.id,
    key: loop.key,
    ref: loop.key,
    number: loop.number,
    url: `/loops/${loop.key}`,
    name: loop.name,
    owner_id: loop.ownerId,
    status: loop.status,
    class: (v?.definition['class'] as string | undefined) ?? null,
    task_ref: loop.task_ref,
    data_class: null,
    version: loop.version,
    current_version: loop.current,
    draft_version: loop.draft,
    paused: loop.paused,
    consecutive_failures: loop.consecutive_failures,
    last_run: last ? { status: last.status, at: last.finished_at ?? last.queued_at } : null,
    created_at: loop.created_at,
    created_by: attribution(loop.created_by),
    updated_at: loop.updated_at,
    updated_by: attribution(loop.updated_by),
    archived_at: loop.archived_at,
  };
}

function nextFiresOf(loop: LoopRecord, count: number): string[] {
  if (loop.status !== 'active') return [];
  const t = triggersOf(versionOf(loop, loop.current))[0];
  if (!t) return [];
  return nextFires(str(t['cron']), str(t['timezone'], 'UTC'), mockLoops.now(), count);
}

function toVersion(loop: LoopRecord, v: VersionRecord) {
  return {
    id: uuid('7000', loop.number * 100 + v.version),
    loop_key: loop.key,
    version: v.version,
    state: v.state,
    definition: v.definition,
    allowed_tools: allowedTools(v.definition),
    policies: policies(v.definition),
    created_at: v.created_at,
    created_by: v.created_by,
    published_at: v.published_at,
    published_by: v.published_by,
  };
}

function toDetail(loop: LoopRecord) {
  const cur = versionOf(loop, loop.current);
  const draft = versionOf(loop, loop.draft);
  return {
    loop: toLoop(loop),
    current: cur ? toVersion(loop, cur) : null,
    draft: draft ? toVersion(loop, draft) : null,
    next_fires: nextFiresOf(loop, 5),
    stats: stats(loop),
  };
}

function triggerSummary(loop: LoopRecord): string {
  const crons = triggersOf(shownVersion(loop));
  return crons.length === 0
    ? 'Manual'
    : crons.map((t) => `${str(t['cron'])} (${str(t['timezone'], 'UTC')})`).join('; ');
}

/** The newest run queued or running as its ref (`L-7/run-8`), else `null` (list `running_run`). */
function runningRun(loop: LoopRecord): string | null {
  const live = loop.runs.filter((r) => r.status === 'queued' || r.status === 'running');
  const newest = live.reduce<RunRecord | undefined>(
    (best, r) => (best === undefined || r.number > best.number ? r : best),
    undefined,
  );
  return newest === undefined ? null : `${loop.key}/run-${String(newest.number)}`;
}

function toListItem(loop: LoopRecord) {
  return {
    ...toLoop(loop),
    running_run: runningRun(loop),
    trigger_summary: triggerSummary(loop),
    next_fire: nextFiresOf(loop, 1)[0] ?? null,
    pending_reviews: pendingReviews(loop),
    runs_7d: stats(loop).runs,
  };
}

/** Every company module has a read toolset (D9). */
const COMPANY_MODULES = [
  'tasks',
  'notes',
  'meetings',
  'threads',
  'web',
  'product',
  'ab',
  'revenue',
  'crm',
];

function allowedTools(def: Json): string[] {
  const reads = COMPANY_MODULES.map((m) => `toolset:${m}`);
  const writes = ((def['writes'] as string[] | undefined) ?? []).map((w) => `tool:${w}`);
  return ['toolset:core', ...reads, ...writes, 'tool:loops.report_run'];
}

function policies(def: Json): Json {
  const mode =
    ((def['output'] as { policy?: string } | undefined)?.policy ?? 'review') === 'direct'
      ? 'direct'
      : 'review';
  const out: Json = {};
  for (const w of (def['writes'] as string[] | undefined) ?? []) {
    out[`${w.split('.')[0] ?? ''}:write`] = { mode };
  }
  out['*'] = { mode: 'deny' };
  return out;
}

function accessOf(loop: LoopRecord) {
  const v = versionOf(loop, loop.draft) ?? versionOf(loop, loop.current);
  const def = v?.definition ?? {};
  const body = {
    reads: def['reads'],
    writes: def['writes'],
    allowed_tools: allowedTools(def),
    policies: policies(def),
    task_mode: def['task_mode'],
    outbound: [],
  };
  const internet = (
    def['reads'] as { internet?: { search?: boolean; fetch?: boolean } } | undefined
  )?.internet;
  return {
    version: v?.version ?? 0,
    class: def['class'],
    template: def['template'] ?? null,
    ...body,
    // What the owner holds now, none when the loop declares the open web; the digest omits it.
    classes: internet?.search === true || internet?.fetch === true ? [] : ['crm.pii', 'revenue'],
    digest: digestOf(body),
  };
}

function toRun(loop: LoopRecord, r: RunRecord, viewerId: string) {
  const restricted = r.contentOwner !== viewerId;
  return {
    id: r.id,
    ref: `${loop.key}/run-${String(r.number)}`,
    loop_key: loop.key,
    number: r.number,
    version: r.version,
    trigger_kind: r.trigger_kind,
    trigger_key: r.trigger_key,
    mode: r.mode,
    status: r.status,
    skip_reason: r.skip_reason,
    queued_at: r.queued_at,
    started_at: r.started_at,
    finished_at: r.finished_at,
    summary: restricted ? null : r.summary,
    result: restricted ? null : r.result,
    error_class: r.error_class,
    error_message: restricted ? null : r.error_message,
    thread_ref: r.thread_ref,
    attempt: r.attempt,
    tool_calls: r.tool_calls,
    proposals: r.proposals,
    task_creates: r.task_creates,
    writes: r.writes,
    turns: r.turns,
    usage: r.usage,
    content_restricted: restricted,
  };
}

function toOutput(o: OutputRecord, restricted: boolean) {
  return {
    id: o.id,
    kind: o.kind,
    tool: o.tool,
    target_ref: o.target_ref,
    proposal_ref: o.proposal_ref,
    state: outputState(o),
    confidence: o.confidence,
    preview: restricted ? null : o.preview,
    created_at: o.created_at,
  };
}

function toTemplate(t: (typeof FIXTURE_TEMPLATES)[number]) {
  return {
    id: t.id,
    rev: t.rev,
    name: t.name,
    description: t.description,
    instructions: t.description,
    class: t.class,
    available: t.available,
    available_in: t.available_in,
    missing: t.missing,
    trigger: t.trigger,
    reads: t.reads,
    writes: t.writes,
    output: t.output,
    task_mode: t.task_mode,
    inputs: t.inputs,
  };
}

// ---------------------------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------------------------

const noStore = { 'Cache-Control': 'no-store' };
const forbidden = (reason?: string) =>
  problem(403, 'forbidden', 'This request was refused', reason ? { reason } : {});
const notFound = () => problem(404, 'not_found', 'Not found');
const conflict = (detail: string, reason?: string) =>
  problem(409, 'conflict', 'Conflict', { detail, ...(reason ? { reason } : {}) });
const invalid = (
  pointer: string,
  message: string,
  code = 'invalid',
  status = 422,
  reason?: string,
) =>
  problem(status, status === 400 ? 'invalid_query' : 'validation_failed', 'Invalid request', {
    detail: message,
    errors: [{ pointer, code, message }],
    ...(reason ? { reason } : {}),
  });
const invalidDefinition = (problems: DefinitionProblem[]) =>
  problem(422, 'validation_failed', 'Invalid definition', {
    detail: 'the definition is not valid',
    errors: problems,
    reason: 'invalid_definition',
  });

function injectedFailure(): Response | undefined {
  const f = mockLoops.failWrites;
  if (f && f.times > 0) {
    f.times -= 1;
    return problem(
      f.status,
      f.status >= 500 ? 'internal' : 'validation_failed',
      'Failure',
      f.detail === undefined ? {} : { detail: f.detail },
    );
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
const isRecord = (v: unknown): v is Json =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

interface WriteContext {
  auth: Authed;
  body: Json;
  request: Request;
  admin: boolean;
}

async function write(
  request: Request,
  options: { body?: 'required' | 'optional' | 'none' },
  run: (context: WriteContext) => Response | Promise<Response>,
): Promise<Response> {
  const auth = authenticateUnsafe(request);
  if (auth instanceof Response) return auth;
  const raw = await readBody(request);
  mockLoops.writes.push({
    method: request.method,
    path: new URL(request.url).pathname,
    idempotencyKey: request.headers.get('Idempotency-Key'),
    ifMatch: request.headers.get('If-Match'),
    body: typeof raw === 'symbol' ? undefined : raw,
  });
  if (mockLoops.delayMs > 0) await delay(mockLoops.delayMs);
  const failure = injectedFailure();
  if (failure) return failure;
  if (typeof raw === 'symbol' || (raw !== undefined && !isRecord(raw)))
    return problem(400, 'malformed_request', 'The body must be a JSON object');
  if (options.body === 'required' && raw === undefined)
    return problem(400, 'malformed_request', 'The body is required');
  const body = raw ?? {};
  const userId = auth.session.userId;
  const release = await store.lock(request, userId);
  try {
    const replay = store.replay(request, userId, body);
    if (replay) return replay;
    const response = await run({ auth, body, request, admin: roleOf(auth) === 'admin' });
    return response.ok ? store.remember(request, userId, body, response) : response;
  } finally {
    release();
  }
}

async function read(): Promise<Authed | Response> {
  const auth = authenticate();
  if (mockLoops.delayMs > 0) await delay(mockLoops.delayMs);
  return auth;
}

/** The loop for a key the viewer may see: a guest sees none (404). */
function visible(auth: Authed, param: string): LoopRecord | Response {
  if (roleOf(auth) === 'guest') return notFound();
  const loop = mockLoops.loops.get(decodeURIComponent(param).toUpperCase());
  if (!loop || (loop.status === 'archived' && loop.archived_at === null)) return notFound();
  return loop;
}
const canManage = (auth: Authed, loop: LoopRecord): boolean =>
  roleOf(auth) === 'admin' || loop.ownerId === auth.session.userId;

function ifMatch(request: Request): number | undefined | Response {
  const header = request.headers.get('If-Match');
  if (header === null) return undefined;
  if (!/^"[1-9]\d*"$/.test(header)) return problem(422, 'validation_failed', 'Invalid If-Match');
  return Number(header.slice(1, -1));
}

function stale(loop: LoopRecord, expected: number | undefined): Response | undefined {
  return expected !== undefined && expected !== loop.version
    ? problem(412, 'version_conflict', 'This changed since it was read', {
        current_version: loop.version,
        current: toLoop(loop),
      })
    : undefined;
}

function unavailableDetail(def: Json): string | undefined {
  const cls = def['class'];
  const templateId =
    typeof def['template'] === 'string' ? def['template'].split('@')[0] : undefined;
  const template = templateId ? FIXTURE_TEMPLATES.find((t) => t.id === templateId) : undefined;
  if (template && !template.available)
    return `class or template unavailable: template ${template.id} needs: ${template.missing.join(', ')}`;
  if (cls === 'sandbox')
    return 'class or template unavailable: the sandbox class needs a sandbox host';
  if (cls === 'agent' && !mockLoops.agentAvailable)
    return 'class or template unavailable: the agent class needs the AI service';
  return undefined;
}
const classUnavailable = (detail: string) =>
  problem(422, 'validation_failed', 'Unavailable', {
    detail,
    reason: 'class_unavailable',
  });

// ---------------------------------------------------------------------------------------------
// Changes
// ---------------------------------------------------------------------------------------------

function loopChanged(
  loop: LoopRecord,
  event: string,
  op: 'created' | 'updated',
  request?: Request,
  fields?: string[],
): void {
  const clientKey = request?.headers.get('Idempotency-Key') ?? null;
  commitChange([`entity:${loop.key}`, 'collection:loops'], {
    ref: loop.key,
    event_type: `loops.loop.${event}`,
    op,
    version: loop.version,
    ...(fields === undefined ? {} : { fields }),
    ...(clientKey === null ? {} : { client_key: clientKey }),
  });
}

function runChanged(loop: LoopRecord, run: RunRecord, event: string): void {
  const ref = `${loop.key}/run-${String(run.number)}`;
  commitChange([`entity:${ref}`, 'collection:loop_runs', 'collection:loops'], {
    ref,
    event_type: `loops.run.${event}`,
    op: 'updated',
    version: 1,
  });
}

function touch(loop: LoopRecord, userId: string): void {
  loop.version += 1;
  loop.updated_at = iso(mockLoops.now());
  loop.updated_by = userId;
}

// ---------------------------------------------------------------------------------------------
// Runs
// ---------------------------------------------------------------------------------------------

const activeRuns = (loop: LoopRecord, mode?: 'normal' | 'test'): RunRecord[] =>
  loop.runs.filter((r) => (mode === undefined || r.mode === mode) && !isFinal(r.status));

function createRun(
  loop: LoopRecord,
  mode: 'normal' | 'test',
  versionKind: 'current' | 'draft',
  trigger: 'cron' | 'manual',
): RunRecord {
  const run = blankRun(loop, loop.nextRun, mode, trigger, iso(mockLoops.now()));
  loop.nextRun += 1;
  run.version = (versionKind === 'draft' ? loop.draft : loop.current) ?? 1;
  const def = versionOf(loop, run.version)?.definition ?? {};
  const concurrency =
    (def['concurrency'] as { mode?: string } | undefined)?.mode ?? 'skip_if_running';
  if (
    mode === 'normal' &&
    concurrency === 'skip_if_running' &&
    activeRuns(loop, 'normal').length > 0
  ) {
    run.status = 'skipped';
    run.skip_reason = 'skip_if_running';
    run.finished_at = run.queued_at;
  }
  loop.runs.push(run);
  runChanged(loop, run, run.status === 'skipped' ? 'skipped' : 'queued');
  if (run.status === 'queued') scheduleAutoplay(loop, run);
  return run;
}

function scheduleAutoplay(loop: LoopRecord, run: RunRecord): void {
  if (!mockLoops.autoplay) return;
  timers.push(
    setTimeout(() => {
      advanceMockRun(loop.key, run.number);
      timers.push(
        setTimeout(() => {
          advanceMockRun(loop.key, run.number);
        }, 3000),
      );
    }, 1200),
  );
}

function previewFor(loop: LoopRecord, tool: string): unknown {
  const kind = tool.split('.')[0] ?? 'item';
  return {
    title: kind === 'notes' ? `${loop.name}: what changed this week` : `Suggested ${kind} item`,
    markdown:
      kind === 'notes'
        ? '## This week\n\n- 4 tasks finished, including [[T-205]]\n- 2 notes updated\n\nNothing here is written: this is a test run.'
        : 'A suggestion the loop would make on a real run.',
  };
}

/**
 * Moves a run one step: `queued` to `running`, then `running` to its end (`succeeded` for a normal
 * run, `test` for a test run). Returns the run, or `undefined` when it is unknown or ended.
 */
export function advanceMockRun(key: string, number: number): RunRecord | undefined {
  const loop = mockLoops.loops.get(key);
  const run = loop?.runs.find((r) => r.number === number);
  if (!loop || !run || isFinal(run.status)) return undefined;
  if (run.status === 'queued') {
    run.status = 'running';
    run.started_at = iso(mockLoops.now());
    run.contentOwner = loop.ownerId;
    run.events = [{ seq: 1, at: run.started_at, kind: 'status', payload: { status: 'running' } }];
    runChanged(loop, run, 'started');
    return run;
  }
  return finishMockRun(
    key,
    number,
    run.mode === 'test' ? { status: 'test' } : { status: 'succeeded' },
  );
}

export interface FinishOptions {
  status?: RunStatus;
  summary?: string;
  errorClass?: string;
  errorMessage?: string;
  outputs?: {
    kind: string;
    tool: string | null;
    target?: string;
    proposal?: string;
    confidence?: number;
    state: string;
  }[];
  tookMs?: number;
  tokens?: number;
}

/** Ends a run in `status` (default `succeeded`), with the loop-level effects of a real end. */
export function finishMockRun(
  key: string,
  number: number,
  options: FinishOptions = {},
): RunRecord | undefined {
  const loop = mockLoops.loops.get(key);
  const run = loop?.runs.find((r) => r.number === number);
  if (!loop || !run || isFinal(run.status)) return undefined;
  const now = mockLoops.now();
  if (run.status === 'queued') {
    run.started_at = iso(now);
    run.contentOwner = loop.ownerId;
  }
  const status = options.status ?? (run.mode === 'test' ? 'test' : 'succeeded');
  const def = versionOf(loop, run.version)?.definition ?? {};
  run.status = status;
  run.finished_at = iso(
    Math.max(now, Date.parse(run.started_at ?? run.queued_at) + (options.tookMs ?? 1000)),
  );
  run.summary =
    options.summary ??
    (status === 'test' ? 'Test run: nothing was written' : status === 'cancelled' ? null : 'Done');
  run.error_class =
    options.errorClass ??
    (status === 'failed' ? 'executor_error' : status === 'timed_out' ? 'timeout' : null);
  run.error_message =
    options.errorMessage ?? (run.error_class ? 'The run stopped before it finished.' : null);
  run.tool_calls = 6;
  run.turns = 4;
  run.usage = {
    input_tokens: Math.round((options.tokens ?? 3000) * 0.8),
    output_tokens: Math.round((options.tokens ?? 3000) * 0.2),
  };
  const writes = (def['writes'] as string[] | undefined) ?? [];
  if (options.outputs) {
    run.outputs = options.outputs.map((o, i) => ({
      id: uuid('5000', loop.number * 1000 + run.number * 10 + i),
      kind: o.kind,
      tool: o.tool,
      target_ref: o.target ?? null,
      proposal_ref: o.proposal ?? null,
      confidence: o.confidence ?? null,
      state: o.state,
      preview: null,
      created_at: run.finished_at ?? iso(now),
    }));
  } else if (status === 'test') {
    run.outputs = writes.slice(0, 1).map((tool, i) => ({
      id: uuid('5000', loop.number * 1000 + run.number * 10 + i),
      kind: 'entity_create',
      tool,
      target_ref: null,
      proposal_ref: null,
      confidence: null,
      state: 'test',
      preview: previewFor(loop, tool),
      created_at: run.finished_at ?? iso(now),
    }));
  } else if (status === 'succeeded' && writes[0] === 'notes.create') {
    run.outputs = [
      {
        id: uuid('5000', loop.number * 1000 + run.number * 10),
        kind: 'entity_create',
        tool: 'notes.create',
        target_ref: `N-${String(100 + run.number)}`,
        proposal_ref: null,
        confidence: null,
        state: 'applied',
        preview: null,
        created_at: iso(now),
      },
    ];
  }
  run.writes = run.outputs.filter((o) => o.state === 'applied').length;
  run.proposals = run.outputs.filter((o) => o.proposal_ref !== null).length;
  if (status === 'succeeded' && run.outputs.some((o) => o.state === 'pending'))
    run.status = 'needs_review';
  run.events = eventsFor(run, str(def['class'], 'agent'), loop);

  // The loop-level effects (normal runs only: tests and skips leave the counters alone).
  let paused = false;
  if (run.mode === 'normal' && run.status !== 'skipped' && run.status !== 'cancelled') {
    if (run.status === 'failed' || run.status === 'timed_out') {
      loop.consecutive_failures += 1;
      if (loop.consecutive_failures >= 3 && loop.status === 'active') {
        loop.status = 'paused';
        loop.paused = {
          reason: 'Paused after 3 failed runs',
          cause: 'auto_failures',
          paused_at: iso(now),
          cancel_running: false,
        };
        loop.version += 1;
        loop.updated_at = iso(now);
        paused = true;
      }
    } else loop.consecutive_failures = 0;
  }
  const event =
    run.status === 'timed_out' || run.status === 'failed'
      ? 'failed'
      : run.status === 'cancelled'
        ? 'cancelled'
        : run.status === 'needs_review'
          ? 'needs_review'
          : 'succeeded';
  runChanged(loop, run, event);
  if (paused) loopChanged(loop, 'paused', 'updated');
  return run;
}

// ---------------------------------------------------------------------------------------------
// Test controls
// ---------------------------------------------------------------------------------------------

/** A new pending loop proposal arriving for `key` (a run output and its notice on `user:me`). */
export function announceMockLoopProposal(
  key: string,
  proposalKey: string,
  runNumber?: number,
): void {
  const loop = mockLoops.loops.get(key);
  const p = loopProposals.lookup(proposalKey);
  if (!loop || !p) return;
  const run =
    (runNumber === undefined ? loop.runs.at(-1) : loop.runs.find((r) => r.number === runNumber)) ??
    undefined;
  if (run && !run.outputs.some((o) => o.proposal_ref === proposalKey)) {
    run.outputs.push({
      id: uuid('5000', loop.number * 1000 + run.number * 10 + run.outputs.length),
      kind: p.class === 'long_text' ? 'draft' : p.class,
      tool: null,
      target_ref: null,
      proposal_ref: proposalKey,
      confidence: p.confidence ?? null,
      state: 'pending',
      preview: null,
      created_at: iso(mockLoops.now()),
    });
    run.proposals += 1;
  }
  emitNotify('user:me', { kind: 'review.proposal.submitted' });
}

// ---------------------------------------------------------------------------------------------
// Refs
// ---------------------------------------------------------------------------------------------

/** Fictional companies and meetings the Loops fixtures point at, so chips show names in `dev:mock`. */
const FIXTURE_REF_TITLES: Record<string, { title: string; module: string; type: string }> = {
  'C-KESTREL': { title: 'Kestrel Robotics', module: 'crm', type: 'company' },
  'C-TESSELLATE': { title: 'Tessellate AI', module: 'crm', type: 'company' },
  'C-DRIFTWOOD': { title: 'Driftwood CMS', module: 'crm', type: 'company' },
  'C-HALCYON': { title: 'Halcyon Pay', module: 'crm', type: 'company' },
};

/** A ref only the Loops fixtures know (companies they enrich); other modules' refs are not theirs. */
export function resolveMockLoopFixtureRef(ref: string): ResolvedRefDto | undefined {
  const known = FIXTURE_REF_TITLES[ref.toUpperCase()];
  if (!known) return undefined;
  const key = ref.toUpperCase() === ref ? ref : `C-${ref.slice(2).toLowerCase()}`;
  const n = Object.keys(FIXTURE_REF_TITLES).indexOf(ref.toUpperCase()) + 1;
  return {
    ref: key,
    canonical_ref: key,
    id: `0198f0c0-5000-7000-8000-${String(n).padStart(12, '0')}`,
    module: known.module,
    entity_type: known.type,
    title: known.title,
    chip_state: null,
    state: 'active',
    url: `/${known.module}/${key}`,
  };
}

/** `L-n` and `L-n/run-m` as the ref resolver answers them (metadata follows the loop's visibility). */
export function resolveMockLoop(ref: string, userId: string): ResolvedRefDto | undefined {
  const m = /^(L-\d+)(?:\/run-(\d+))?$/i.exec(ref);
  if (!m) return undefined;
  const user = findMockUser(userId);
  if (!user || user.role === 'guest') return undefined;
  const loop = mockLoops.loops.get((m[1] ?? '').toUpperCase());
  if (!loop) return undefined;
  if (m[2] === undefined) {
    return {
      ref: loop.key,
      canonical_ref: loop.key,
      id: loop.id,
      module: 'loops',
      entity_type: 'loop',
      title: loop.name,
      chip_state: loop.status,
      state: loop.status === 'archived' ? 'archived' : 'active',
      url: `/loops/${loop.key}`,
    };
  }
  const run = loop.runs.find((r) => r.number === Number(m[2]));
  if (!run) return undefined;
  return {
    ref: `${loop.key}/run-${String(run.number)}`,
    canonical_ref: `${loop.key}/run-${String(run.number)}`,
    id: run.id,
    module: 'loops',
    entity_type: 'run',
    title: `Run of ${loop.name}`,
    chip_state: run.status,
    state: 'active',
    url: `/loops/${loop.key}/runs/${String(run.number)}`,
  };
}

// ---------------------------------------------------------------------------------------------
// Handlers
// ---------------------------------------------------------------------------------------------

const LIST_FIELDS = ['status', 'owner', 'class', 'name', 'task', 'running'] as const;

function sortLoops(items: LoopRecord[], sort: string | null): LoopRecord[] {
  const desc = sort?.startsWith('-') ?? true;
  const field = (sort ?? '-created_at').replace(/^-/, '');
  const value = (l: LoopRecord): string | number => {
    switch (field) {
      case 'name':
        return l.name.toLowerCase();
      case 'updated_at':
        return l.updated_at;
      case 'last_run_at':
        return lastNormal(l)?.finished_at ?? '';
      case 'status':
        return l.status;
      default:
        return l.created_at;
    }
  };
  return [...items].sort((a, b) => {
    const x = value(a);
    const y = value(b);
    const c = x < y ? -1 : x > y ? 1 : a.number - b.number;
    return desc ? -c : c;
  });
}

function filterLoops(auth: Authed, text: string): LoopRecord[] | Response {
  if (roleOf(auth) === 'guest') return [];
  let items = [...mockLoops.loops.values()].filter((l) => l.status !== 'archived');
  const free: string[] = [];
  for (const token of text.split(/\s+/).filter(Boolean)) {
    const m = /^([a-z_]+):(.+)$/.exec(token);
    if (!m) {
      free.push(token.toLowerCase());
      continue;
    }
    const [, field = '', value = ''] = m;
    if (!(LIST_FIELDS as readonly string[]).includes(field))
      return problem(400, 'invalid_query', 'Invalid query', { detail: `unknown field ${field}` });
    items = items.filter((l) => {
      if (field === 'status') return l.status === value;
      if (field === 'owner') return l.ownerId === (value === '@me' ? auth.session.userId : value);
      if (field === 'class') return shownVersion(l)?.definition['class'] === value;
      if (field === 'task') return l.task_ref === value;
      // `running:true` is a run queued or running; `running:false` is none (HL4).
      if (field === 'running') return (runningRun(l) !== null) === (value === 'true');
      return l.name.toLowerCase().includes(value.toLowerCase());
    });
  }
  return items.filter((l) => free.every((w) => l.name.toLowerCase().includes(w)));
}

function pageOf(items: LoopRecord[], limit: number, cursor: string | null, total: boolean) {
  const start = cursor === null ? 0 : Number(decodeCursor(cursor) ?? 0);
  const slice = items.slice(start, start + limit);
  const next = start + limit < items.length ? encodeCursor(start + limit) : null;
  return {
    items: slice.map(toListItem),
    next_cursor: next,
    ...(total ? { total: items.length, total_capped: false } : {}),
  };
}

export const loopHandlers: HttpHandler[] = [
  // The module's refs for the peek and the palette; every other ref falls through to the shell's.
  http.get<{ ref: string }>('/api/v1/refs/:ref', ({ params }) => {
    const auth = authenticate();
    if (auth instanceof Response) return undefined;
    const answer = resolveMockLoop(decodeURIComponent(params.ref), auth.session.userId);
    return answer ? HttpResponse.json(answer, { headers: noStore }) : undefined;
  }),

  // The tools a loop may declare (PL8-4 D6); needs a person who can write loops.
  http.get('/api/v1/loops/plugin-tools', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    if (roleOf(auth) === 'guest') return forbidden();
    const tools = __WRAPT_CORE__ ? { ...FIXTURE_PLUGIN_TOOLS, groups: [] } : FIXTURE_PLUGIN_TOOLS;
    return HttpResponse.json(tools, { headers: noStore });
  }),

  http.get('/api/v1/loop-templates', async () => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    return HttpResponse.json(
      { items: [...FIXTURE_TEMPLATES].sort((a, b) => (a.id < b.id ? -1 : 1)).map(toTemplate) },
      { headers: noStore },
    );
  }),

  // --- verbs first: `:key` would also match `L-1:pause` --------------------------------------
  http.post('/api/v1/loops\\:query', ({ request }) =>
    write(request, { body: 'optional' }, ({ auth, body }) => {
      const found = filterLoops(auth, typeof body['text'] === 'string' ? body['text'] : '');
      if (found instanceof Response) return found;
      const limit = typeof body['limit'] === 'number' ? body['limit'] : 50;
      if (!Number.isInteger(limit) || limit < 1 || limit > 200)
        return invalid('/limit', 'Use 1 to 200.', 'out_of_range');
      const sorted = sortLoops(found, null);
      const groupBy = body['group_by'];
      if (isRecord(groupBy) && typeof groupBy['field'] === 'string') {
        const field = groupBy['field'];
        const keyOf = (l: LoopRecord): string =>
          field === 'owner'
            ? l.ownerId
            : field === 'class'
              ? String(shownVersion(l)?.definition['class'])
              : field === 'last_run_status'
                ? (lastNormal(l)?.status ?? 'none')
                : field === 'paused_cause'
                  ? (l.paused?.cause ?? 'none')
                  : l.status;
        const groups = new Map<string, LoopRecord[]>();
        for (const l of sorted) groups.set(keyOf(l), [...(groups.get(keyOf(l)) ?? []), l]);
        return HttpResponse.json(
          {
            groups: [...groups].map(([key, items]) => ({
              key,
              count: items.length,
              items: items.slice(0, limit).map(toListItem),
              next_cursor: null,
            })),
          },
          { headers: noStore },
        );
      }
      return HttpResponse.json(
        pageOf(
          sorted,
          limit,
          typeof body['cursor'] === 'string' ? body['cursor'] : null,
          body['include_total'] === true,
        ),
        { headers: noStore },
      );
    }),
  ),

  http.post('/api/v1/loops\\:previewSchedule', ({ request }) =>
    write(request, { body: 'required' }, ({ body }) => {
      const cron = body['cron'];
      if (typeof cron !== 'string' || !parseCron(cron))
        return invalid('/cron', 'Use a 5-field cron pattern.');
      const zone = body['timezone'] ?? 'UTC';
      if (typeof zone !== 'string' || !validZone(zone))
        return invalid('/timezone', 'Use an IANA time zone.');
      return HttpResponse.json({ fires: nextFires(cron, zone, mockLoops.now(), 5) });
    }),
  ),

  http.post('/api/v1/loops\\:freeze', ({ request }) =>
    write(request, { body: 'optional' }, ({ body, admin, auth }) => {
      if (!admin) return forbidden();
      if (mockState.stepUpRequired)
        return problem(403, 'step_up_required', 'Sign in again to continue');
      const reason = body['reason'];
      if (
        reason !== undefined &&
        reason !== null &&
        (typeof reason !== 'string' || reason.length > 500)
      )
        return invalid('/reason', 'Use at most 500 characters.');
      let changed = 0;
      for (const loop of mockLoops.loops.values()) {
        if (loop.status !== 'active') continue;
        loop.status = 'paused';
        loop.paused = {
          reason:
            typeof reason === 'string' && reason.trim() !== ''
              ? reason.trim()
              : 'Frozen by an admin',
          cause: 'frozen',
          paused_at: iso(mockLoops.now()),
          cancel_running: false,
        };
        touch(loop, auth.session.userId);
        loopChanged(loop, 'paused', 'updated');
        changed += 1;
      }
      return HttpResponse.json({ changed });
    }),
  ),

  http.post('/api/v1/loops\\:unfreeze', ({ request }) =>
    write(request, { body: 'none' }, ({ admin, auth }) => {
      if (!admin) return forbidden();
      if (mockState.stepUpRequired)
        return problem(403, 'step_up_required', 'Sign in again to continue');
      let changed = 0;
      for (const loop of mockLoops.loops.values()) {
        if (loop.status !== 'paused' || loop.paused?.cause !== 'frozen') continue;
        loop.status = 'active';
        loop.paused = null;
        loop.consecutive_failures = 0;
        touch(loop, auth.session.userId);
        loopChanged(loop, 'resumed', 'updated');
        changed += 1;
      }
      return HttpResponse.json({ changed });
    }),
  ),

  http.post<{ key: string }>('/api/v1/loops/:key\\:saveDraft', ({ request, params }) =>
    write(request, { body: 'required' }, ({ auth, body, admin }) => {
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      if (!canManage(auth, loop)) return forbidden('not_owner');
      const expected = ifMatch(request);
      if (expected instanceof Response) return expected;
      const old = stale(loop, expected);
      if (old) return old;
      if (loop.status === 'archived')
        return conflict('loop is not active (archived)', 'loop_not_active');
      const keepsCreate = shownVersion(loop)?.definition['task_mode'] === 'create';
      const result = normaliseDefinition(body['definition'], {
        templates: TEMPLATES,
        admin,
        keepsCreate,
      });
      if ('problems' in result) return invalidDefinition(result.problems);
      const now = iso(mockLoops.now());
      const existing = versionOf(loop, loop.draft);
      const pinned =
        existing && loop.runs.some((r) => r.mode === 'test' && r.version === existing.version);
      let draft: VersionRecord;
      if (existing && !pinned) {
        existing.definition = result.definition;
        draft = existing;
      } else {
        if (existing) existing.state = 'superseded';
        const number = Math.max(...loop.versions.map((v) => v.version)) + 1;
        draft = {
          version: number,
          state: 'draft',
          definition: result.definition,
          created_at: now,
          created_by: auth.session.userId,
          published_at: null,
          published_by: null,
        };
        loop.versions.push(draft);
        loop.draft = number;
      }
      touch(loop, auth.session.userId);
      loopChanged(loop, 'updated', 'updated', request, ['draft_version']);
      return HttpResponse.json(toVersion(loop, draft), { headers: etag(loop.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/loops/:key\\:publish', ({ request, params }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      if (!canManage(auth, loop)) return forbidden('not_owner');
      const expected = ifMatch(request);
      if (expected instanceof Response) return expected;
      const old = stale(loop, expected);
      if (old) return old;
      if (loop.status === 'archived')
        return conflict('loop is not active (archived)', 'loop_not_active');
      const draft = versionOf(loop, loop.draft);
      if (!draft) return conflict('there is no draft to publish');
      if (body['access_digest'] !== accessOf(loop).digest)
        return conflict('the effective access changed since it was confirmed', 'access_changed');
      if (str(draft.definition['instructions']).trim() === '')
        return invalidDefinition([
          {
            pointer: '/definition/instructions',
            code: 'required',
            message: 'Write the instructions.',
          },
        ]);
      const detail = unavailableDetail(draft.definition);
      if (detail) return classUnavailable(detail);
      const now = iso(mockLoops.now());
      const current = versionOf(loop, loop.current);
      if (current) current.state = 'superseded';
      draft.state = 'published';
      draft.published_at = now;
      draft.published_by = auth.session.userId;
      loop.current = draft.version;
      loop.draft = null;
      const activated = loop.status === 'draft';
      if (activated) loop.status = 'active';
      touch(loop, auth.session.userId);
      loopChanged(loop, 'version_published', 'updated', request, ['current_version']);
      return HttpResponse.json(toLoop(loop), { headers: etag(loop.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/loops/:key\\:pause', ({ request, params }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      if (!canManage(auth, loop)) return forbidden('not_owner');
      const expected = ifMatch(request);
      if (expected instanceof Response) return expected;
      const old = stale(loop, expected);
      if (old) return old;
      const reason = typeof body['reason'] === 'string' ? body['reason'].trim() : '';
      if (reason.length < 1 || reason.length > 500)
        return invalid('/reason', 'Use 1 to 500 characters.');
      if (loop.status !== 'active')
        return conflict(`loop is not active (${loop.status})`, 'loop_not_active');
      const cancel = body['cancel_running'] === true;
      loop.status = 'paused';
      loop.paused = {
        reason,
        cause: 'manual',
        paused_at: iso(mockLoops.now()),
        cancel_running: cancel,
      };
      touch(loop, auth.session.userId);
      loopChanged(loop, 'paused', 'updated', request, ['status']);
      if (cancel)
        for (const run of activeRuns(loop))
          finishMockRun(loop.key, run.number, { status: 'cancelled' });
      return HttpResponse.json(toLoop(loop), { headers: etag(loop.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/loops/:key\\:resume', ({ request, params }) =>
    write(request, { body: 'none' }, ({ auth, admin }) => {
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      if (!canManage(auth, loop)) return forbidden('not_owner');
      const expected = ifMatch(request);
      if (expected instanceof Response) return expected;
      const old = stale(loop, expected);
      if (old) return old;
      if (loop.status !== 'paused')
        return conflict(`loop is not paused (${loop.status})`, 'loop_not_active');
      if (loop.paused?.cause === 'frozen' && !admin) return forbidden();
      loop.status = 'active';
      loop.paused = null;
      loop.consecutive_failures = 0;
      touch(loop, auth.session.userId);
      loopChanged(loop, 'resumed', 'updated', request, ['status']);
      return HttpResponse.json(toLoop(loop), { headers: etag(loop.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/loops/:key\\:archive', ({ request, params }) =>
    write(request, { body: 'none' }, ({ auth }) => {
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      if (!canManage(auth, loop)) return forbidden('not_owner');
      const expected = ifMatch(request);
      if (expected instanceof Response) return expected;
      const old = stale(loop, expected);
      if (old) return old;
      if (loop.status === 'archived')
        return conflict('loop is not active (archived)', 'loop_not_active');
      loop.status = 'archived';
      loop.archived_at = iso(mockLoops.now());
      loop.paused = null;
      touch(loop, auth.session.userId);
      loopChanged(loop, 'archived', 'updated', request, ['status']);
      return HttpResponse.json(toLoop(loop), { headers: etag(loop.version) });
    }),
  ),

  http.post<{ key: string }>('/api/v1/loops/:key\\:run', ({ request, params }) =>
    write(request, { body: 'required' }, ({ auth, body }) => {
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      const mode = body['mode'];
      const version = body['version'];
      if (mode !== 'normal' && mode !== 'test') return invalid('/mode', 'Use normal or test.');
      if (version !== 'current' && version !== 'draft')
        return invalid('/version', 'Use current or draft.');
      if (mode === 'normal' && version === 'draft')
        return invalid('/version', 'A draft can only be tested.', 'draft_is_for_tests');
      if (mode === 'normal' && !canManage(auth, loop)) return forbidden('not_owner');
      if (mode === 'test' && roleOf(auth) === 'guest') return forbidden();
      if (loop.status === 'archived')
        return conflict('loop is not active (archived)', 'loop_not_active');
      if (loop.paused?.cause === 'frozen')
        return conflict('loop is not active (frozen)', 'loop_not_active');
      if (mode === 'normal' && loop.status === 'draft')
        return conflict('loop is not active (draft)', 'loop_not_active');
      if (version === 'current' && loop.current === null)
        return conflict('the loop has no published version');
      if (version === 'draft' && loop.draft === null) return conflict('the loop has no draft');
      const def =
        versionOf(loop, version === 'draft' ? loop.draft : loop.current)?.definition ?? {};
      const detail = unavailableDetail(def);
      if (detail) return classUnavailable(detail);
      const run = createRun(loop, mode, version, 'manual');
      return HttpResponse.json(toRun(loop, run, auth.session.userId), {
        status: 202,
        headers: noStore,
      });
    }),
  ),

  http.post<{ key: string; n: string }>(
    '/api/v1/loops/:key/runs/:n\\:cancel',
    ({ request, params }) =>
      write(request, { body: 'none' }, ({ auth }) => {
        const loop = visible(auth, params.key);
        if (loop instanceof Response) return loop;
        const run = /^\d+$/.test(params.n)
          ? loop.runs.find((r) => r.number === Number(params.n))
          : undefined;
        if (!run) return notFound();
        if (!canManage(auth, loop)) return forbidden('not_owner');
        if (isFinal(run.status)) return conflict('the run has already ended');
        const done = finishMockRun(loop.key, run.number, { status: 'cancelled' }) ?? run;
        return HttpResponse.json(toRun(loop, done, auth.session.userId));
      }),
  ),

  // --- the list and create -------------------------------------------------------------------
  http.get('/api/v1/loops', async ({ request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    // `project` (PJ5) is the current project's slug; the mock holds one project's loops, so it
    // is accepted and does not narrow the list.
    const params = listParams(request, [
      'q',
      'sort',
      'limit',
      'cursor',
      'include_total',
      'project',
    ]);
    if (params instanceof Response) return params;
    const rawLimit = params.get('limit');
    const limit = rawLimit === null ? 50 : /^\d+$/.test(rawLimit) ? Number(rawLimit) : NaN;
    if (!(limit >= 1 && limit <= 200))
      return problem(400, 'invalid_query', 'limit must be from 1 to 200');
    const found = filterLoops(auth, params.get('q') ?? '');
    if (found instanceof Response) return found;
    return HttpResponse.json(
      pageOf(
        sortLoops(found, params.get('sort')),
        limit,
        params.get('cursor'),
        params.get('include_total') === 'true',
      ),
      { headers: noStore },
    );
  }),

  http.post('/api/v1/loops', ({ request }) =>
    write(request, { body: 'required' }, ({ auth, body, admin }) => {
      if (roleOf(auth) === 'guest') return forbidden();
      const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
      if (name.length < 1 || name.length > 200) return invalid('/name', 'Use 1 to 200 characters.');
      const task = body['task_ref'];
      if (
        task !== undefined &&
        task !== null &&
        (typeof task !== 'string' || !/^T-\d+$/.test(task))
      )
        return invalid('/task_ref', 'Use a task key such as T-12.');
      const result = normaliseDefinition(body['definition'] ?? {}, { templates: TEMPLATES, admin });
      if ('problems' in result) return invalidDefinition(result.problems);
      const number = mockLoops.nextNumber;
      mockLoops.nextNumber += 1;
      const now = iso(mockLoops.now());
      const userId = auth.session.userId;
      const loop: LoopRecord = {
        id: uuid('4000', number),
        number,
        key: `L-${String(number)}`,
        name,
        ownerId: userId,
        status: 'draft',
        task_ref: typeof task === 'string' ? task : null,
        version: 1,
        created_at: now,
        created_by: userId,
        updated_at: now,
        updated_by: userId,
        paused: null,
        consecutive_failures: 0,
        archived_at: null,
        current: null,
        draft: 1,
        versions: [
          {
            version: 1,
            state: 'draft',
            definition: result.definition,
            created_at: now,
            created_by: userId,
            published_at: null,
            published_by: null,
          },
        ],
        runs: [],
        nextRun: 1,
      };
      mockLoops.loops.set(loop.key, loop);
      loopChanged(loop, 'created', 'created', request);
      return HttpResponse.json(toDetail(loop), {
        status: 201,
        headers: { Location: `/api/v1/loops/${loop.key}`, ...etag(loop.version) },
      });
    }),
  ),

  // --- one loop --------------------------------------------------------------------------------
  http.get<{ key: string }>('/api/v1/loops/:key/versions', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const loop = visible(auth, params.key);
    if (loop instanceof Response) return loop;
    const items = [...loop.versions]
      .sort((a, b) => b.version - a.version)
      .map((v) => ({
        version: v.version,
        state: v.state,
        class: v.definition['class'],
        template: v.definition['template'] ?? null,
        created_at: v.created_at,
        published_at: v.published_at,
      }));
    return HttpResponse.json({ items }, { headers: noStore });
  }),

  http.get<{ key: string; n: string }>('/api/v1/loops/:key/versions/:n', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const loop = visible(auth, params.key);
    if (loop instanceof Response) return loop;
    const v = /^\d+$/.test(params.n) ? versionOf(loop, Number(params.n)) : undefined;
    return v ? HttpResponse.json(toVersion(loop, v), { headers: noStore }) : notFound();
  }),

  http.get<{ key: string }>('/api/v1/loops/:key/access', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const loop = visible(auth, params.key);
    if (loop instanceof Response) return loop;
    return HttpResponse.json(accessOf(loop), { headers: noStore });
  }),

  http.get<{ key: string }>('/api/v1/loops/:key/reviews', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const loop = visible(auth, params.key);
    if (loop instanceof Response) return loop;
    const admin = roleOf(auth) === 'admin';
    const items: { kind: string; proposal_ref: string; run_ref: string }[] = [];
    for (const run of [...loop.runs].reverse()) {
      for (const o of [...run.outputs].reverse()) {
        if (o.proposal_ref === null) continue;
        const p = loopProposals.lookup(o.proposal_ref);
        if (!p || p.state !== 'pending' || p.test) continue;
        if (!admin && !p.reviewers.includes(auth.session.userId)) continue;
        items.push({
          kind: o.kind,
          proposal_ref: o.proposal_ref,
          run_ref: `${loop.key}/run-${String(run.number)}`,
        });
      }
    }
    return HttpResponse.json({ items: items.slice(0, 50) }, { headers: noStore });
  }),

  http.get<{ key: string }>('/api/v1/loops/:key/runs', async ({ params, request }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const loop = visible(auth, params.key);
    if (loop instanceof Response) return loop;
    const q = listParams(request, ['status', 'limit', 'cursor']);
    if (q instanceof Response) return q;
    const rawLimit = q.get('limit');
    const limit = rawLimit === null ? 50 : /^\d+$/.test(rawLimit) ? Number(rawLimit) : NaN;
    if (!(limit >= 1 && limit <= 100))
      return problem(400, 'invalid_query', 'limit must be from 1 to 100');
    const status = q.get('status');
    const cursor = q.get('cursor');
    if (cursor !== null && !/^\d+$/.test(cursor))
      return problem(400, 'invalid_query', 'Invalid cursor');
    const all = [...loop.runs]
      .reverse()
      .filter(
        (r) =>
          (status === null || r.status === status) &&
          (cursor === null || r.number < Number(cursor)),
      );
    const page = all.slice(0, limit);
    return HttpResponse.json(
      {
        items: page.map((r) => toRun(loop, r, auth.session.userId)),
        next_cursor: all.length > limit ? String(page.at(-1)?.number) : null,
      },
      { headers: noStore },
    );
  }),

  http.get<{ key: string; n: string }>(
    '/api/v1/loops/:key/runs/:n/events',
    async ({ params, request }) => {
      const auth = await read();
      if (auth instanceof Response) return auth;
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      const run = /^\d+$/.test(params.n)
        ? loop.runs.find((r) => r.number === Number(params.n))
        : undefined;
      if (!run || run.contentOwner !== auth.session.userId) return notFound();
      const q = listParams(request, ['after_seq', 'limit']);
      if (q instanceof Response) return q;
      const after = q.get('after_seq') === null ? 0 : Number(q.get('after_seq'));
      const limit = q.get('limit') === null ? 200 : Number(q.get('limit'));
      if (!Number.isInteger(after) || after < 0 || !(limit >= 1 && limit <= 1000))
        return problem(400, 'invalid_query', 'Invalid query parameter');
      return HttpResponse.json(
        { items: run.events.filter((e) => e.seq > after).slice(0, limit) },
        { headers: noStore },
      );
    },
  ),

  http.get<{ key: string; n: string }>('/api/v1/loops/:key/runs/:n', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const loop = visible(auth, params.key);
    if (loop instanceof Response) return loop;
    const run = /^\d+$/.test(params.n)
      ? loop.runs.find((r) => r.number === Number(params.n))
      : undefined;
    if (!run) return notFound();
    const restricted = run.contentOwner !== auth.session.userId;
    return HttpResponse.json(
      {
        run: toRun(loop, run, auth.session.userId),
        outputs: run.outputs.map((o) => toOutput(o, restricted)),
      },
      { headers: noStore },
    );
  }),

  http.get<{ key: string }>('/api/v1/loops/:key', async ({ params }) => {
    const auth = await read();
    if (auth instanceof Response) return auth;
    const loop = visible(auth, params.key);
    if (loop instanceof Response) return loop;
    return HttpResponse.json(toDetail(loop), { headers: { ...noStore, ...etag(loop.version) } });
  }),

  http.patch<{ key: string }>('/api/v1/loops/:key', ({ request, params }) =>
    write(request, { body: 'required' }, ({ auth, body, admin }) => {
      const loop = visible(auth, params.key);
      if (loop instanceof Response) return loop;
      if (!canManage(auth, loop)) return forbidden('not_owner');
      const expected = ifMatch(request);
      if (expected instanceof Response) return expected;
      const old = stale(loop, expected);
      if (old) return old;
      if (Object.keys(body).some((k) => !['name', 'task_ref', 'owner_id'].includes(k)))
        return problem(400, 'unknown_field', 'Unknown field');
      const fields: string[] = [];
      if (body['name'] !== undefined && body['name'] !== null) {
        const name = typeof body['name'] === 'string' ? body['name'].trim() : '';
        if (name.length < 1 || name.length > 200)
          return invalid('/name', 'Use 1 to 200 characters.');
        if (name !== loop.name) fields.push('name');
        loop.name = name;
      }
      if ('task_ref' in body) {
        const task = body['task_ref'];
        if (task !== null && (typeof task !== 'string' || !/^T-\d+$/.test(task)))
          return invalid('/task_ref', 'Use a task key such as T-12.');
        loop.task_ref = task;
        fields.push('task_ref');
      }
      if (body['owner_id'] !== undefined && body['owner_id'] !== null) {
        if (!admin) return forbidden();
        if (typeof body['owner_id'] !== 'string' || !findMockUser(body['owner_id']))
          return invalid('/owner_id', 'Choose an active person.', 'invalid_owner');
        loop.ownerId = body['owner_id'];
        fields.push('owner_id');
      }
      touch(loop, auth.session.userId);
      loopChanged(loop, 'updated', 'updated', request, fields);
      return HttpResponse.json(toLoop(loop), { headers: etag(loop.version) });
    }),
  ),
];

/**
 * The plugin tools visual spec (PL8-4): L-2 declares one tool its plugin still offers and one the
 * plugin no longer has, so the loop dialog shows an unavailable reference with Remove.
 */
export function seedMockRetiredPluginTool(): void {
  const loop = mockLoops.loops.get('L-2');
  if (!loop) return;
  for (const v of loop.versions) {
    const reads = isRecord(v.definition['reads']) ? v.definition['reads'] : {};
    v.definition = {
      ...v.definition,
      reads: { ...reads, plugin_tools: ['acme-sync.status', 'acme-sync.retired_report'] },
    };
  }
}
