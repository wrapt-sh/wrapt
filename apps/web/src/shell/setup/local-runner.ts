import { ApiError, newIdempotencyKey, unwrap } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import { writeErrorMessage } from '@/shell/states/write-error';
import type { LocalRunnerStatus } from './local-runner-types';
import { disableLocalRunner, enableLocalRunner, fetchLocalRunner } from './panel-api';

/**
 * Turning on worktrees, the managed local runner of OV2 (`/api/v1/admin/local-runner`), for the
 * places that do it without a button: the hidden page `/setup/local` of the desktop app and the
 * Done panel of a `local` setup in the browser (OV3b D2 step 5, D8). Both send the person's
 * acknowledgement, which they gave on the choice of a Wrapt on this computer (D3).
 */

/** How often the runner is read while it starts, stops or becomes available. */
export const WORKTREES_POLL_MS = 1000;

/** Why the local runner cannot be switched on here, by the API's stable codes. */
const REASON_COPY: ReadonlyMap<string, string> = new Map([
  ['more_than_one_person', 'More than one person uses this instance.'],
  ['not_local_instance', 'This instance is not running on the computer you are using.'],
  ['server_is_root', 'The server runs as root.'],
  ['server_in_container', 'The server runs in a container.'],
  ['tools_missing', 'Git, tmux, Node.js and Claude Code, Codex or OpenCode must be installed.'],
]);

/** Codes whose server message names more than the friendly copy does (the missing tools). */
const SERVER_MESSAGE_WINS: ReadonlySet<string> = new Set(['tools_missing']);

/**
 * Refusals that waiting cannot change. Only the agents' tools arrive by themselves (the server
 * installs them after `ready`), so any other code ends the wait for `available` at once. A code
 * that is not listed, such as one of the runner's own doctor, may follow from the missing tools.
 */
const PERMANENT_REASONS: ReadonlySet<string> = new Set([
  'more_than_one_person',
  'not_local_instance',
  'server_is_root',
  'server_in_container',
  'toolchain_missing',
  'profile_name_taken',
  'service_account_conflict',
  'run_root_overlaps_protected',
]);

/** A refusal for people: the friendly copy of a known code, else the server's sentence. */
export function reasonText(code: string, message?: string): string {
  const said = message === undefined || message === '' ? undefined : message;
  if (said !== undefined && SERVER_MESSAGE_WINS.has(code)) return said;
  return REASON_COPY.get(code) ?? said ?? code.replaceAll('_', ' ');
}

/** The sentence of a server without the local runner (404). */
export const NO_WORKTREES_TEXT = 'This version of Wrapt has no worktrees.';

/** Why worktrees cannot be turned on: the runner's reasons, or that the server has none. */
export function refusalText(runner: LocalRunnerStatus | null): string {
  if (runner === null) return NO_WORKTREES_TEXT;
  const reasons = runner.reasons.map((r) => reasonText(r.code, r.message));
  return reasons.length > 0 ? reasons.join(' ') : 'Worktrees cannot be turned on here.';
}

/** Worktrees did not turn on, for a reason the runner's state gave (not a refused request). */
export class WorktreesError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'WorktreesError';
  }
}

/** A failure of {@link turnOnWorktrees} as one sentence for people. */
export function worktreesFailureText(error: unknown): string {
  if (error instanceof WorktreesError) return error.message;
  if (error instanceof ApiError && error.kind === 'conflict') {
    const code = error.problem?.reason;
    return code === undefined ? error.message : reasonText(code, error.message);
  }
  return writeErrorMessage(error, 'turn on worktrees');
}

/** `GET /admin/local-runner`: the status, or `null` when the server has no local runner (404). */
export async function readLocalRunner(
  api: PlatformApi,
  signal?: AbortSignal,
): Promise<LocalRunnerStatus | null> {
  const result = await fetchLocalRunner(api, signal);
  if (result.response.status === 404) return null;
  return unwrap(result);
}

export interface TurnOnWorktreesOptions {
  /** How long to wait for `available` before enabling (the tools install after `ready`). */
  availableWithinMs?: number;
  /** How long to wait for `off` (recovery) and then for `running`. */
  settleWithinMs?: number;
  pollMs?: number;
  /** Tests: the wait between reads, and the clock. */
  sleep?: (ms: number) => Promise<void>;
  now?: () => number;
}

const wait = (ms: number) =>
  new Promise<void>((resolve) => {
    setTimeout(resolve, ms);
  });

/**
 * Turns worktrees on and waits until the runner runs. Every write is read first, so a second run
 * skips what the first one finished:
 *
 * 1. Read the runner. While it is neither enabled nor `available`, read again until it is, or
 *    until `availableWithinMs` passed (the server installs the agents' tools after `ready`). A
 *    refusal that no wait changes ({@link PERMANENT_REASONS}) ends it at once.
 * 2. Running already: done. Enabled but `failed`: the recovery, because a second
 *    `:enable` alone returns at once while the supervisor stays failed: `:disable`, wait for
 *    `off`, then enable. `stopping`: wait for `off`.
 * 3. `:enable` with `{acknowledge: true}`, unless it is enabled already (`starting`).
 * 4. Read until `running`; `failed` ends the wait at once with the runner's last error.
 *
 * A refused request throws its `ApiError` (a conflict with its reason, `step_up_required`); a
 * state that ends the wait throws a {@link WorktreesError}.
 */
export async function turnOnWorktrees(
  api: PlatformApi,
  {
    availableWithinMs = 0,
    settleWithinMs = 120_000,
    pollMs = WORKTREES_POLL_MS,
    sleep = wait,
    now = Date.now,
  }: TurnOnWorktreesOptions = {},
): Promise<LocalRunnerStatus> {
  const read = async (): Promise<LocalRunnerStatus> => {
    const runner = await readLocalRunner(api);
    if (runner === null) throw new WorktreesError(NO_WORKTREES_TEXT);
    return runner;
  };
  /** Reads until `done` holds; `fail` ends the wait with its sentence. */
  const until = async (
    done: (runner: LocalRunnerStatus) => boolean,
    fail: (runner: LocalRunnerStatus) => string | null,
    within: number,
    late: (runner: LocalRunnerStatus) => string,
  ): Promise<LocalRunnerStatus> => {
    const deadline = now() + within;
    for (;;) {
      const runner = await read();
      if (done(runner)) return runner;
      const failed = fail(runner);
      if (failed !== null) throw new WorktreesError(failed);
      if (now() >= deadline) throw new WorktreesError(late(runner));
      await sleep(pollMs);
    }
  };

  let runner = await until(
    (r) => r.enabled || r.available,
    (r) => (r.reasons.some((x) => PERMANENT_REASONS.has(x.code)) ? refusalText(r) : null),
    availableWithinMs,
    refusalText,
  );
  if (runner.enabled && runner.state === 'running') return runner;
  if (runner.enabled && runner.state === 'failed') {
    await disableLocalRunner(api, newIdempotencyKey());
    runner = await until(
      (r) => r.state === 'off',
      () => null,
      settleWithinMs,
      () => 'The worktree runner did not stop in time.',
    );
  } else if (runner.state === 'stopping') {
    runner = await until(
      (r) => r.state === 'off',
      () => null,
      settleWithinMs,
      () => 'The worktree runner did not stop in time.',
    );
  }
  if (!runner.enabled) await enableLocalRunner(api, newIdempotencyKey());
  return until(
    (r) => r.state === 'running',
    (r) =>
      r.state === 'failed'
        ? `The worktree runner did not start: ${r.last_error ?? 'the server gave no reason.'}`
        : null,
    settleWithinMs,
    () => 'The worktree runner did not start in time.',
  );
}
