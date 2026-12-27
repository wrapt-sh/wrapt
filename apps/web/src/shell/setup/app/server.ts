import { useCallback, useEffect, useRef, useState } from 'react';
import type { ListedStep, StepState } from '../look/Steps';
import { stepTitle, type SetupStepId } from '../plan/steps';
import type { AppHost, ServerState, ServerStep } from './host';

/** How often a page asks the app how its server is. */
export const STATE_POLL_MS = 500;

/** Follows the server while `on`; `refresh` asks at once. */
export function useServer(host: AppHost, on: boolean): [ServerState | null, () => void] {
  const [state, setState] = useState<ServerState | null>(null);
  const busy = useRef(false);
  const refresh = useCallback(() => {
    if (busy.current) return;
    busy.current = true;
    host
      .state()
      .then(setState, () => {
        // The next read tries again.
      })
      .finally(() => {
        busy.current = false;
      });
  }, [host]);
  useEffect(() => {
    if (!on) return undefined;
    refresh();
    const timer = setInterval(refresh, STATE_POLL_MS);
    return () => {
      clearInterval(timer);
    };
  }, [on, refresh]);
  return [state, refresh];
}

const WORD = { mac: 'this Mac', linux: 'this computer', win: 'this PC' } as const;
/** "this Mac". */
export const hereOf = (state: ServerState): string => WORD[state.computer];

/** What is wrong with the computer, not with Wrapt: the first step of the list. */
const COMPUTER_CODES: ReadonlySet<string> = new Set([
  'postgres_missing',
  'postgres_wrong_version',
  'port_in_use',
  'already_running',
]);

const capital = (text: string): string => text.charAt(0).toUpperCase() + text.slice(1);

/** Why the server did not start, in a sentence for people. */
export function failureText(state: ServerState): string {
  const here = hereOf(state);
  switch (state.code) {
    case 'postgres_missing':
      return `Wrapt needs PostgreSQL 17 on ${here}, and it is not installed.`;
    case 'postgres_wrong_version':
      return typeof state.found === 'string'
        ? `${capital(here)} has PostgreSQL ${state.found}. Wrapt needs version 17.`
        : `Wrapt needs PostgreSQL version 17, and ${here} has another version.`;
    case 'port_in_use':
      return typeof state.port === 'number'
        ? `Another program is using port ${String(state.port)}, which this Wrapt answers on. Quit that program, then try again.`
        : 'Another program is using the port this Wrapt answers on. Quit that program, then try again.';
    case 'already_running':
      // The app is never open twice: the server that holds this Wrapt's data runs outside it.
      return `Wrapt on ${here} is already running outside this app, for example in a terminal. Open it in your browser, or stop it and try again.`;
    case 'backup_failed':
      return 'Wrapt could not save a backup before updating, so it did not update. Your data is unchanged.';
    case 'server_failed':
      return 'Wrapt stopped five times in ten minutes.';
    case 'origin_refused':
    case 'origin_changed':
      return `Wrapt on ${here} answered at an unexpected address, so it was not opened.`;
    default:
      return `Wrapt could not start on ${here}.`;
  }
}

/** The app calls the folders step "worktrees". */
const idOf = (id: string): SetupStepId => (id === 'worktrees' ? 'agents' : (id as SetupStepId));
const STATE_OF: Record<ServerStep['state'], StepState> = {
  pending: 'todo',
  running: 'running',
  done: 'done',
  failed: 'failed',
  skipped: 'skipped',
};

/** The whole list of a setup in the app: the server's own start, then the steps of its page. */
export function setupList(state: ServerState): ListedStep[] {
  const here = hereOf(state);
  const ready = state.state === 'ready';
  const failed = state.state === 'failed';
  const atComputer = failed && COMPUTER_CODES.has(state.code ?? '');
  const checked = ready || (failed && !atComputer) || state.progress?.includes('postgres_starting');
  const steps = state.setup?.steps ?? [];
  const begun = steps.some((step) => step.state !== 'pending');
  return [
    {
      id: 'check',
      title: `Checking ${here}`,
      state: atComputer ? 'failed' : checked === true ? 'done' : 'running',
    },
    {
      id: 'start',
      title: `Starting Wrapt on ${here}`,
      state: ready
        ? 'done'
        : failed && !atComputer
          ? 'failed'
          : checked === true
            ? 'running'
            : 'todo',
    },
    ...steps.map((step, i) => ({
      id: step.id,
      title: stepTitle(idOf(step.id)),
      // Between the server's answer and the page's first report, the first step is under way.
      state: ready && !begun && i === 0 ? ('running' as const) : STATE_OF[step.state],
    })),
  ];
}

/** The steps of an update: the server says it saves a backup before it changes anything. */
export function updateList(state: ServerState): ListedStep[] {
  const ready = state.state === 'ready';
  const migrating = state.progress?.includes('migrating') === true;
  return [
    { id: 'backup', title: 'Saving a backup', state: ready || migrating ? 'done' : 'running' },
    {
      id: 'update',
      title: 'Updating Wrapt',
      state: ready ? 'done' : migrating ? 'running' : 'todo',
    },
    { id: 'start', title: 'Starting Wrapt', state: ready ? 'done' : 'todo' },
  ];
}
