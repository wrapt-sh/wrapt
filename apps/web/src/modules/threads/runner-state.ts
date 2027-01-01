import type { RunnerOption, RunnerRef, RunnerState } from '@wrapt/api-client/platform';
import { clockTime, runnerQueueText, startingMinutes } from './format';
import type { Thread } from './types';

/**
 * The facts a runner's state words need. `RunnerOption`, `RunnerRef`, `QueueRunner`, the thread
 * header's `ThreadRunner` and the admin `RunnerProfile` all carry them (OV4e, plan D1).
 */
export interface RunnerStateFacts {
  state: RunnerState;
  running?: number | null | undefined;
  max_running?: number | null | undefined;
  last_seen?: string | null | undefined;
  /** When a runner that starts again is ready; its state is `offline` until then. */
  starting_until?: string | null | undefined;
}

/** Who reads the word: administrators say "Disabled", everyone else "Turned off" (mockup `rnStatePill`). */
export type RunnerAudience = 'admin' | 'member';

const LABEL: Record<RunnerState, string> = {
  online: 'Online',
  full: 'Full',
  offline: 'Offline',
  never_seen: 'Never connected',
  disabled: 'Turned off',
  draining: 'Draining',
  retired: 'Unpaired',
};

/** The pill word of a state (mockup `rnStatePill`). */
export function runnerStateLabel(state: RunnerState, audience: RunnerAudience = 'member'): string {
  return state === 'disabled' && audience === 'admin' ? 'Disabled' : LABEL[state];
}

/** "Starting, about 14 min" for a runner that starts again, `null` for any other. */
function startingText(runner: RunnerStateFacts): string | null {
  const minutes = startingMinutes(runner);
  return minutes === null ? null : `Starting, about ${String(minutes)} min`;
}

/** What the state pill says: how long a starting runner still needs, else the word of the state. */
export const runnerPillText = (
  runner: RunnerStateFacts,
  audience: RunnerAudience = 'member',
): string => startingText(runner) ?? runnerStateLabel(runner.state, audience);

/**
 * How the state pill looks, as `@wrapt/ui` `Pill` props (mockup `rnStatePill`): `run` is green,
 * `idle` has the warning dot, `draft` is the outlined pill without a dot. `warn` adds the
 * warning ink of the mockup's `.pill.reauth` (Full and Draining).
 */
export function runnerStateTone(state: RunnerState): {
  variant: 'run' | 'idle' | 'draft';
  warn: boolean;
} {
  switch (state) {
    case 'online':
      return { variant: 'run', warn: false };
    case 'full':
    case 'draining':
      return { variant: 'idle', warn: true };
    case 'offline':
    case 'disabled':
      return { variant: 'idle', warn: false };
    case 'never_seen':
    case 'retired':
      return { variant: 'draft', warn: false };
  }
}

/** "2/4" beside an Online or Full pill when the runner announced a cap; `null` otherwise. */
export function runnerSlots(runner: RunnerStateFacts): string | null {
  if (runner.state !== 'online' && runner.state !== 'full') return null;
  if (runner.max_running === undefined || runner.max_running === null) return null;
  return `${String(runner.running ?? 0)}/${String(runner.max_running)}`;
}

/** "14:05" when the lease was ever renewed, `null` otherwise. */
export const runnerLastSeen = (runner: Pick<RunnerStateFacts, 'last_seen'>): string | null =>
  runner.last_seen ? clockTime(runner.last_seen) : null;

/**
 * The state in words (the thread header chip's popover; mockup `rnStateText`): "Online · 2 of 4
 * running", "Full (4/4)", "Starting, about 14 min", "Offline · last seen 14:05", "Never connected",
 * "Draining", "Turned off", "Unpaired".
 */
export function runnerStateText(runner: RunnerStateFacts): string {
  const running = String(runner.running ?? 0);
  const max =
    runner.max_running === undefined || runner.max_running === null
      ? null
      : String(runner.max_running);
  switch (runner.state) {
    case 'online':
      return max ? `Online · ${running} of ${max} running` : `Online · ${running} running`;
    case 'full':
      return max ? `Full (${running}/${max})` : 'Full';
    case 'offline': {
      const starting = startingText(runner);
      if (starting !== null) return starting;
      const seen = runnerLastSeen(runner);
      return seen ? `Offline · last seen ${seen}` : 'Offline';
    }
    case 'never_seen':
    case 'draining':
    case 'disabled':
    case 'retired':
      return LABEL[runner.state];
  }
}

/** Whether a new thread may choose a runner in this state (draining ones are shown, not chosen). */
export const runnerSelectable = (state: RunnerState): boolean =>
  state !== 'draining' && state !== 'disabled' && state !== 'retired';

/**
 * Why a default cannot be used, after its name (mockup `rnWhyNot`): "is draining", "is turned
 * off", "was unpaired"; `null` when its state takes new threads.
 */
export function runnerWhyNot(state: RunnerState): string | null {
  switch (state) {
    case 'draining':
      return 'is draining';
    case 'disabled':
      return 'is turned off';
    case 'retired':
      return 'was unpaired';
    case 'online':
    case 'full':
    case 'offline':
    case 'never_seen':
      return null;
  }
}

/** What the New thread dialog preselects and says (plan D2). */
export interface RunnerPreselect {
  /** The runner chosen at first: the default, when it can take the thread; else `null`. */
  name: string | null;
  /** Why nothing is preselected ("lab-docker is draining; pick a runner."); `null` when something is. */
  note: string | null;
}

/**
 * The runner the New thread dialog starts with: the project's default, else the instance default,
 * when it is in the list the viewer may name and not draining. Otherwise nothing is preselected,
 * and the note says why from the `RunnerRef` (mockup `rnNote`): "lab-docker is draining; pick a
 * runner.", "... is turned off", "... was unpaired", "You may not use ...", "No default runner".
 */
export function preselectRunner(
  runners: readonly RunnerOption[],
  projectDefault: RunnerRef | null | undefined,
  instanceDefault: RunnerRef | null | undefined,
): RunnerPreselect {
  const ref = projectDefault ?? instanceDefault ?? null;
  if (ref === null) return { name: null, note: 'No default runner; pick a runner.' };
  if (!ref.allowed) return { name: null, note: `You may not use ${ref.name}; pick a runner.` };
  const why = runnerWhyNot(ref.state);
  if (why !== null) return { name: null, note: `${ref.name} ${why}; pick a runner.` };
  const listed = runners.find((r) => r.name === ref.name);
  if (!listed || !runnerSelectable(listed.state))
    return { name: null, note: `${ref.name} is not available; pick a runner.` };
  return { name: ref.name, note: null };
}

/**
 * The runner part of the start dialog's wait line: a full, offline or never connected runner says
 * the thread will wait for it (the OV4a sentences); `null` for a runner that starts the thread now.
 */
export function runnerWaitText(runner: RunnerOption): string | null {
  switch (runner.state) {
    case 'full':
      return runnerQueueText('runner_busy', runner);
    case 'offline':
    case 'never_seen':
      return runnerQueueText('runner_offline', {
        ...runner,
        // A runner that never connected has no time to name, whatever the wire carried.
        last_seen: runner.state === 'never_seen' ? null : runner.last_seen,
      });
    case 'online':
    case 'draining':
    case 'disabled':
    case 'retired':
      return null;
  }
}

/**
 * What "Continue on another runner" does (OV4e D7): a thread with no sandbox has not started and
 * is `moved`; one with a sandbox is pinned to its runner, so a new thread `continued` it.
 */
export const continueMode = (thread: Pick<Thread, 'sandbox'>): 'moved' | 'continued' =>
  thread.sandbox ? 'continued' : 'moved';

/** The branch the thread works on (its first repository's), `null` without a repository. */
export const continueBranch = (thread: Pick<Thread, 'repos'>): string | null =>
  thread.repos[0]?.branch ?? null;

/** The runners the dialog offers: all but the one the thread waits for. */
export const continueRunners = (
  runners: readonly RunnerOption[],
  waitingFor: string | null | undefined,
): RunnerOption[] => runners.filter((r) => r.name !== waitingFor);
