import type { AppHost, FoundTool, ServerState, ServerStep, StartOptions } from './host';

/** Tests: the desktop app, answering from a script. Every name and key is fictional. */

export const options = (change: Partial<StartOptions> = {}): StartOptions => ({
  platform: 'mac',
  word: 'this Mac',
  local_card: 'set_up',
  local_id: null,
  runner_shown: true,
  runner_exists: false,
  ...change,
});

export const tool = (id: string, change: Partial<FoundTool> = {}): FoundTool => ({
  id,
  found: true,
  version: '2.1.4',
  localModels: [],
  connected: false,
  imported: [],
  notImported: [],
  failure: null,
  ...change,
});

export const step = (
  id: string,
  state: ServerStep['state'] = 'pending',
  reason: string | null = null,
): ServerStep => ({ id, state, reason, optional: id !== 'account' && id !== 'finish' });

export const server = (change: Partial<ServerState> = {}): ServerState => ({
  state: 'stopped',
  computer: 'mac',
  setup: null,
  ...change,
});

/** The setup's own part of {@link server}. */
export const setup = (
  steps: ServerStep[],
  change: { loaded?: boolean; finished?: boolean } = {},
): NonNullable<ServerState['setup']> => ({ steps, loaded: true, finished: false, ...change });

export interface FakeHost extends AppHost {
  /** Every call that does something, as `name` or `name argument`. */
  calls: string[];
  /** What `state()` answers from now on. */
  now: ServerState;
}

export function fakeHost(change: Partial<AppHost> = {}, start: ServerState = server()): FakeHost {
  const calls: string[] = [];
  const did =
    (name: string) =>
    (...args: unknown[]): Promise<void> => {
      calls.push([name, ...args.map((arg) => JSON.stringify(arg))].join(' '));
      return Promise.resolve();
    };
  const host: FakeHost = {
    calls,
    now: start,
    startOptions: () => Promise.resolve(options()),
    tools: () =>
      Promise.resolve({
        word: 'this Mac',
        tools: [tool('claude'), tool('codex'), tool('opencode')],
      }),
    connect: (id) => {
      calls.push(`connect ${id}`);
      return Promise.resolve({ result: 'connected', imported: ['Claude Code'], notImported: [] });
    },
    cancelConnect: did('cancelConnect'),
    begin: did('begin'),
    state: () => Promise.resolve(host.now),
    decide: did('decide'),
    retryServer: did('retryServer'),
    openSetUp: did('openSetUp'),
    openLocal: did('openLocal'),
    openOutside: did('openOutside'),
    openLink: did('openLink'),
    join: (input) => {
      calls.push(`join ${input}`);
      return Promise.resolve({ kind: 'opened', shown: true });
    },
    signIn: did('signIn'),
    runnerPage: () => {
      calls.push('runnerPage');
    },
    listPage: () => {
      calls.push('listPage');
    },
    ...change,
  };
  return host;
}

/** A command the app refuses: it rejects with the sentence itself, not with an `Error`. */
export function refuse(sentence: string): Promise<never> {
  // eslint-disable-next-line @typescript-eslint/prefer-promise-reject-errors -- what Tauri does
  return Promise.reject(sentence);
}
