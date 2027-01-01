import type { RunnerState } from '@wrapt/api-client/platform';
import type { PoolBucket, SandboxSize, SizeOption, StepView, Thread, ThreadAgent } from './types';

/*
 * Pure text helpers for the Threads screens: pill and size labels, durations, window text and
 * counts (AG6b A3). No dollar amounts anywhere.
 */

type PillInput = Pick<Thread, 'pill'> & { waiting_reason?: Thread['waiting_reason'] };

/** The mockup's colour classes of `.pill`: `run`, `idle`, `done`; `bad` for a failure. */
export type PillTone = 'run' | 'idle' | 'done' | 'bad';

/**
 * The pill text of a thread (PRD-04 section 6, threads-composer D3): a running thread is
 * "Working", a finished turn is "Idle", and "Waiting for you" means an approval or a question is
 * pending. A thread that waits for capacity keeps its status's pill (THR-FR-100); the wait is the
 * pill's tooltip and the line above the composer.
 */
export function pillLabel(thread: PillInput): string {
  switch (thread.pill) {
    case 'running':
      return 'Working';
    case 'starting':
      return 'Starting';
    case 'waiting_for_you':
      return 'Waiting for you';
    case 'idle':
      return 'Idle';
    case 'suspended':
      return 'Suspended';
    case 'queued':
      return 'Queued';
    case 'done':
      return 'Done';
    case 'failed':
      return 'Failed';
  }
}

/** The mockup's `threadPill`: Working is `run`, Waiting for you is amber, Idle is grey. */
export function pillTone(thread: PillInput): PillTone {
  switch (thread.pill) {
    case 'running':
    case 'starting':
      return 'run';
    case 'waiting_for_you':
    case 'queued':
      return 'idle';
    case 'failed':
      return 'bad';
    case 'idle':
    case 'suspended':
    case 'done':
      return 'done';
  }
}

const AGENT_NAMES: Readonly<Partial<Record<string, string>>> = {
  claude: 'Claude Code',
  codex: 'Codex',
  opencode: 'OpenCode',
} satisfies Record<ThreadAgent, string>;

/** The agent's label; an id this build does not know (a newer server) is its own label. */
export const agentName = (agent: ThreadAgent): string => AGENT_NAMES[agent] ?? agent;

/** Whether `id` is an agent the API knows (`ThreadAgent`). */
export const isThreadAgent = (id: string): id is ThreadAgent => Object.hasOwn(AGENT_NAMES, id);

const dot = (label: string): string => label.replace(/\s-\s/g, ' · ');

/** "4 vCPU · 16 GB": the server's label when it has one (its hyphen becomes a middle dot). */
export function sizeLabel(
  size: SandboxSize,
  options: readonly Pick<SizeOption, 'size' | 'label'>[] = [],
): string {
  const found = options.find((o) => o.size === size);
  if (found) return dot(found.label);
  const [cpu, gb] = size.split('x');
  return `${cpu ?? ''} vCPU · ${gb ?? ''} GB`;
}

/** The time a machine took to start: "9.8 s" under a minute (the mockup's `provBlock`), else as `formatDuration`. */
export function provisionDuration(seconds: number): string {
  const tenths = Math.round(Math.max(0, seconds) * 10) / 10;
  return tenths < 60 ? `${tenths.toFixed(1)} s` : formatDuration(seconds);
}

/** "14 s", "1 min 5 s", "2 min", "1 h 2 min". */
export function formatDuration(seconds: number): string {
  const total = Math.max(0, Math.round(seconds));
  if (total < 60) return `${String(total)} s`;
  if (total < 3600) {
    const m = Math.floor(total / 60);
    const s = total % 60;
    return s === 0 ? `${String(m)} min` : `${String(m)} min ${String(s)} s`;
  }
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  return m === 0 ? `${String(h)} h` : `${String(h)} h ${String(m)} min`;
}

/** How long a step took (or has been running); `null` before it starts. */
export function stepDuration(
  step: Pick<StepView, 'started_at' | 'finished_at'>,
  now: number = Date.now(),
): string | null {
  if (!step.started_at) return null;
  const end = step.finished_at ? Date.parse(step.finished_at) : now;
  return formatDuration((end - Date.parse(step.started_at)) / 1000);
}

/** "62%", clamped to 0 to 100. */
export const percentText = (pct: number): string =>
  `${String(Math.round(Math.min(100, Math.max(0, pct))))}%`;

/** A usage window: the percent, or "Not reported" (PRD-04 section 6 change 3). */
export const windowText = (pct: number | null | undefined): string =>
  pct === null || pct === undefined ? 'Not reported' : percentText(pct);

const dayFormat = new Intl.DateTimeFormat('en-US', { month: 'short', day: 'numeric' });

/** How long ago a thread started, short: "just now", "12 min", "2 h", then the day ("Oct 16"). */
export function startedText(iso: string, now: number = Date.now()): string {
  const minutes = Math.max(0, Math.floor((now - Date.parse(iso)) / 60_000));
  if (minutes < 1) return 'just now';
  if (minutes < 60) return `${String(minutes)} min`;
  if (minutes < 1440) return `${String(Math.floor(minutes / 60))} h`;
  return dayFormat.format(new Date(iso));
}

/** "HH:MM" in the reader's time zone. */
export function clockTime(iso: string): string {
  const d = new Date(iso);
  return `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
}

/**
 * "Waiting for capacity; resumes at 14:05": the line for an idle or running thread whose next turn
 * waits for a free account (THR-FR-123, THR-FR-124). `null` for any other wait.
 */
export function capacityLine(
  thread: PillInput & { capacity_resumes_at?: string | null | undefined },
): string | null {
  if (thread.pill !== 'idle' && thread.pill !== 'running') return null;
  if (thread.waiting_reason !== 'capacity') return null;
  return thread.capacity_resumes_at
    ? `Waiting for capacity; resumes at ${clockTime(thread.capacity_resumes_at)}`
    : 'Waiting for capacity';
}

/** "Queued: position 2 · about 14:05". */
export function queueLine(
  position: number | null | undefined,
  estimate: string | null | undefined,
): string {
  if (position === null || position === undefined) return 'Queued';
  const base = `Queued: position ${String(position)}`;
  return estimate ? `${base} · about ${clockTime(estimate)}` : base;
}

/** "950", "12.4k", "1.3M". */
export function compactTokens(n: number): string {
  if (n < 1000) return String(n);
  if (n < 1_000_000) return `${String(Math.round(n / 100) / 10)}k`;
  return `${String(Math.round(n / 100_000) / 10)}M`;
}

/** The pool table's status text (PRD-04 THR-FR-120). */
export function bucketStatusLabel(
  bucket: Pick<PoolBucket, 'status' | 'in_use' | 'slots'> & { cooling_until?: string | null },
): string {
  switch (bucket.status) {
    case 'ok':
      return bucket.in_use > 0 ? 'In use' : 'Free';
    case 'cooling':
      return bucket.cooling_until ? `Resets ${clockTime(bucket.cooling_until)}` : 'Cooling down';
    case 'unhealthy':
      return 'Unhealthy';
    case 'disabled':
      return 'Disabled';
    case 'draining':
      return 'Draining';
  }
}

/** Why a queued thread waits: the server's `Thread.queue_reason` (PRD-04 THR-FR-124). */
export type QueueReasonCode =
  | 'pooled_acceptance_required'
  | 'no_free_seat'
  | 'capacity'
  | 'runner_busy'
  | 'runner_offline'
  | 'runner_not_allowed'
  | 'runner_unavailable'
  | 'local_model_elsewhere';

/** The queue reasons about the runner: the sentence names it and its state, not the agent. */
export type RunnerQueueReason = Extract<
  QueueReasonCode,
  | 'runner_busy'
  | 'runner_offline'
  | 'runner_not_allowed'
  | 'runner_unavailable'
  | 'local_model_elsewhere'
>;

/** Whether a queue reason is about the runner (the owner may then continue elsewhere). */
export const isRunnerQueueReason = (reason: string): reason is RunnerQueueReason =>
  reason === 'runner_busy' ||
  reason === 'runner_offline' ||
  reason === 'runner_not_allowed' ||
  reason === 'runner_unavailable' ||
  reason === 'local_model_elsewhere';

/** The runner a queued thread waits for (`Thread.queue_runner`, OV4a): names and counts only. */
export interface QueueRunnerInfo {
  name: string;
  running: number;
  max_running?: number | null | undefined;
  last_seen?: string | null | undefined;
  /** The runner's state now (OV4e); older servers send none. */
  state?: RunnerState | null | undefined;
  /** When a runner that starts again is ready. */
  starting_until?: string | null | undefined;
}

/**
 * About how many minutes a runner that starts again still needs: at least 1, also when it is late.
 * `null` for a runner that does not start.
 */
export function startingMinutes(
  runner: Pick<QueueRunnerInfo, 'state' | 'starting_until'>,
  now: number = Date.now(),
): number | null {
  if (runner.state !== 'offline' || !runner.starting_until) return null;
  return Math.max(1, Math.ceil((Date.parse(runner.starting_until) - now) / 60_000));
}

/**
 * The sentence of a runner reason: "lab-docker is full (4/4); the thread will start when a slot
 * frees.", "... is starting (about 14 min); ...", "... is offline (last seen 14:05); ...", "... has
 * not connected yet; ...", "You may not use ...", and for a runner that takes no new threads "... is draining and takes no new threads.",
 * "... is turned off.", "... was unpaired." (OV4e). "The runner" when the server named none.
 */
export function runnerQueueText(
  reason: RunnerQueueReason,
  runner?: QueueRunnerInfo | null,
): string {
  const runnerName = runner?.name ?? 'The runner';
  switch (reason) {
    case 'runner_busy': {
      const max = runner?.max_running;
      const counts =
        runner && typeof max === 'number' ? ` (${String(runner.running)}/${String(max)})` : '';
      return `${runnerName} is full${counts}; the thread will start when a slot frees.`;
    }
    case 'runner_offline': {
      // A thread pinned to an unpaired runner waits as offline, with the state "retired".
      if (runner?.state === 'retired') return `${runnerName} was unpaired.`;
      const minutes = runner ? startingMinutes(runner) : null;
      if (minutes !== null)
        return `${runnerName} is starting (about ${String(minutes)} min); the thread will start when it is ready.`;
      return runner?.last_seen
        ? `${runnerName} is offline (last seen ${clockTime(runner.last_seen)}); the thread will start when it reconnects.`
        : `${runnerName} has not connected yet; the thread will start when it connects.`;
    }
    case 'runner_not_allowed':
      return `You may not use ${runner?.name ?? 'the runner'}; ask an administrator.`;
    case 'local_model_elsewhere':
      return `${runnerName} runs somewhere else. A local model runs only for agents in folders on this computer.`;
    case 'runner_unavailable':
      switch (runner?.state) {
        case 'draining':
          return `${runnerName} is draining and takes no new threads.`;
        case 'retired':
          return `${runnerName} was unpaired.`;
        case 'disabled':
          return `${runnerName} is turned off.`;
        default:
          return `${runnerName} takes no new threads.`;
      }
  }
}

/**
 * Whether no account of the agent's provider can run a thread: each has no credential, or is
 * unhealthy, disabled or draining. Busy and cooling accounts count as working (they free up or
 * recover). An agent with no accounts at all has none either.
 */
export function hasNoWorkingAccount(
  buckets: readonly Pick<PoolBucket, 'provider' | 'status' | 'credential'>[],
  agent: ThreadAgent,
): boolean {
  // OpenCode runs on the API-key accounts of either vendor (ADR-0118 OS5c-1).
  const providers: readonly string[] =
    agent === 'claude'
      ? ['anthropic']
      : agent === 'codex'
        ? ['openai']
        : ['anthropic_api', 'openai_api'];
  return !buckets.some(
    (b) =>
      providers.includes(b.provider) &&
      b.credential != null &&
      (b.status === 'ok' || b.status === 'cooling'),
  );
}

/**
 * The sentence for a queue reason (D16.2); the thread's composer and the New thread dialog use it.
 * `agent` is the thread's or the dialog's agent, named in full. `runner` is the thread's
 * `queue_runner`; the runner reasons name it ("The runner" when the server gave none, as in the
 * start dialog's preview). `noWorkingAccount` is true when no account of the agent's provider has a
 * working credential (`hasNoWorkingAccount`): the wait never ends, and the sentence says so
 * instead of "when one frees up".
 */
export function queueReasonText(
  reason: QueueReasonCode,
  agent: ThreadAgent,
  runner?: QueueRunnerInfo | null,
  noWorkingAccount?: boolean,
): string {
  const name = agentName(agent);
  switch (reason) {
    case 'pooled_acceptance_required':
      return `Only shared ${name} accounts are set up, and no admin has accepted shared logins yet.`;
    case 'no_free_seat':
      if (noWorkingAccount === true)
        return `No ${name} account has a working credential, so the thread cannot start.`;
      return `No ${name} account is free right now; the thread starts when one frees up.`;
    case 'capacity':
      return 'All machines are busy; the thread starts when one frees up.';
    case 'runner_busy':
    case 'runner_offline':
    case 'runner_not_allowed':
    case 'runner_unavailable':
    case 'local_model_elsewhere':
      return runnerQueueText(reason, runner);
  }
}

/**
 * Where an administrator reviews the pool for a queue reason ("Review the account pool"); `null`
 * for the runner reasons, which the pool does not explain.
 */
export function queueReasonPoolLink(reason: QueueReasonCode): string | null {
  switch (reason) {
    case 'pooled_acceptance_required':
      return '/admin/threads.pool?accept=1';
    case 'runner_busy':
    case 'runner_offline':
    case 'runner_not_allowed':
    case 'runner_unavailable':
    case 'local_model_elsewhere':
      return null;
    default:
      return '/admin/threads.pool';
  }
}

/** The pill for a bare thread status (the chip and the search row carry the status only). */
export function statusPill(status: string | null | undefined): Thread['pill'] | null {
  switch (status) {
    case 'queued':
      return 'queued';
    case 'provisioning':
    case 'resuming':
      return 'starting';
    case 'idle':
      return 'idle';
    case 'running':
      return 'running';
    case 'suspended':
      return 'suspended';
    case 'done':
      return 'done';
    case 'failed':
      return 'failed';
    default:
      return null;
  }
}

/** The list's status glyphs (mockup `.th-st`); `null` draws nothing. */
export type ThreadGlyph = 'working' | 'waiting' | 'idle' | 'failed';

/** What the glyph rule reads from a summary (or a detail). */
export interface GlyphInput {
  status: Thread['status'];
  waiting_reason?: Thread['waiting_reason'];
  pending_approvals?: number | null | undefined;
  /** A subagent waiting for an approval makes its thread wait too (TC7, mockup `thState`). */
  subagents?: readonly { status: string }[] | null | undefined;
  capacity_resumes_at?: string | null | undefined;
  result?: string | null | undefined;
  failure?: { class: string; detail?: string | null | undefined } | null | undefined;
}

const FAILURE_TEXT: Record<string, string> = {
  boot: 'the machine did not start',
  repo_access: 'no access to a repository',
  driver_failed: 'the agent stopped',
  timeout: 'it ran out of time',
  other: 'it failed',
};

/** A readable failure: the server's short detail, else the class in words. */
export function failureText(failure: NonNullable<GlyphInput['failure']>): string {
  return failure.detail?.trim() || FAILURE_TEXT[failure.class] || 'it failed';
}

/**
 * The glyph and tooltip of a list row (threads-composer D3, TC2 table). Done draws no glyph, but
 * its tooltip ("Done: result") stays on the slot. `runner` names the runner of a queued thread
 * when the caller knows it ("Queued: waits for lab-docker").
 */
export function threadGlyph(
  thread: GlyphInput,
  runner?: string | null,
): { glyph: ThreadGlyph | null; tip: string } {
  if (thread.status === 'done')
    return { glyph: null, tip: thread.result ? `Done: ${thread.result}` : 'Done' };
  if (thread.status === 'failed')
    return {
      glyph: 'failed',
      tip: thread.failure ? `Failed: ${failureText(thread.failure)}` : 'Failed',
    };
  if (
    (thread.pending_approvals ?? 0) > 0 ||
    (thread.subagents ?? []).some((s) => s.status === 'waiting')
  )
    return { glyph: 'waiting', tip: 'Waiting for you' };
  const capacity = thread.waiting_reason === 'capacity';
  const capacityTip = thread.capacity_resumes_at
    ? `Waiting for capacity; resumes at ${clockTime(thread.capacity_resumes_at)}`
    : 'Waiting for capacity';
  switch (thread.status) {
    case 'idle':
      if (thread.waiting_reason === 'approval') return { glyph: 'waiting', tip: 'Waiting for you' };
      return { glyph: 'idle', tip: capacity ? capacityTip : 'Idle' };
    case 'running':
      return capacity ? { glyph: 'idle', tip: capacityTip } : { glyph: 'working', tip: 'Working' };
    case 'provisioning':
    case 'resuming':
      return { glyph: 'working', tip: 'Starting' };
    case 'queued':
      return { glyph: 'idle', tip: runner ? `Queued: waits for ${runner}` : 'Queued' };
    case 'suspended':
      return { glyph: 'idle', tip: 'Suspended' };
  }
}

/**
 * The list filter's label (mockup `thSide`): "Mine", the agents shown or the ones hidden (the
 * shorter side), joined by a middle dot. Empty when nothing is filtered.
 */
export function filterLabel(
  mine: boolean,
  agents: readonly string[] | undefined,
  all: readonly { agent: string; label: string }[],
): string {
  const shown = agents ? all.filter((a) => agents.includes(a.agent)).map((a) => a.label) : [];
  const hidden = agents ? all.filter((a) => !agents.includes(a.agent)).map((a) => a.label) : [];
  const agentsLabel =
    agents === undefined || hidden.length === 0
      ? ''
      : shown.length === 0
        ? 'No agents'
        : shown.length <= hidden.length
          ? shown.join(', ')
          : `Hiding ${hidden.join(', ')}`;
  return [mine ? 'Mine' : '', agentsLabel].filter(Boolean).join(' · ');
}
