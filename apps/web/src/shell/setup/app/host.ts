import type { CredentialAccount } from '../plan/plan';

/**
 * What the setup screens ask the desktop app (ADR-0130 section 3, the "desktop host"). The app
 * bundles these screens, so they can ask before any Wrapt runs. Every call is a command of the
 * app's own page (`apps/desktop/src-tauri/src/commands.rs`); nothing here uses the network.
 */

/** `start_options`: what this computer can do. */
export interface StartOptions {
  platform: 'mac' | 'linux' | 'windows';
  /** "this Mac". */
  word: string;
  local_card: 'set_up' | 'open' | 'windows_off' | 'unavailable';
  local_id: string | null;
  runner_shown: boolean;
  runner_exists: boolean;
}

/** One tool of `local_setup_options`. */
export interface FoundTool {
  id: string;
  found: boolean;
  version: string | null;
  /** OpenCode's models that a model server on this computer runs: they need no login. */
  localModels: string[];
  connected: boolean;
  imported: string[];
  notImported: { name: string; reason: string }[];
  failure: { code: string; message: string; detail: string | null } | null;
}

export type ConnectResult =
  | { result: 'connected'; imported: string[]; notImported: { name: string; reason: string }[] }
  | { result: 'cancelled' }
  | {
      result: 'failed';
      code: string;
      message: string;
      detail: string | null;
      notImported: { name: string; reason: string }[];
    };

export interface ServerStep {
  /** `account`, `worktrees`, `ai:<account>` or `finish`. */
  id: string;
  state: 'pending' | 'running' | 'done' | 'failed' | 'skipped';
  reason: string | null;
  optional: boolean;
}

/** `local_server_state`: the server on this computer, and the setup that runs on it. */
export interface ServerState {
  state: 'stopped' | 'starting' | 'ready' | 'failed';
  computer: 'mac' | 'linux' | 'win';
  progress?: string[];
  code?: string;
  port?: number | null;
  found?: string | null;
  setup: { steps: ServerStep[]; loaded: boolean; finished: boolean } | null;
}

export type Joined = { kind: 'opened'; shown: boolean } | { kind: 'invite'; id: string };

/** A pasted key for OpenCode, when it stores none the app can copy. */
export interface PastedKey {
  account: CredentialAccount;
  secret: string;
}

export interface AppHost {
  startOptions: () => Promise<StartOptions>;
  tools: () => Promise<{ word: string; tools: FoundTool[] }>;
  connect: (id: string) => Promise<ConnectResult>;
  cancelConnect: () => Promise<void>;
  /** Starts the server with these answers; the list follows {@link AppHost.state}. */
  begin: (plugins: readonly string[], keys: readonly PastedKey[]) => Promise<void>;
  state: () => Promise<ServerState>;
  decide: (decision: 'retry' | 'skip') => Promise<void>;
  retryServer: () => Promise<void>;
  /** Continue under the finished list: the new Wrapt comes to the front, at its first project. */
  openSetUp: () => Promise<void>;
  openLocal: (id: string | null) => Promise<void>;
  openOutside: (what: 'logs' | 'postgres_download' | 'in_browser') => Promise<void>;
  openLink: (url: string) => Promise<void>;
  join: (input: string) => Promise<Joined>;
  signIn: (id: string) => Promise<void>;
  /** The app's page for lending this computer to a team. */
  runnerPage: () => void;
  /** The app's list of Wrapts. */
  listPage: () => void;
}

/** A command's refusal is a sentence for people. */
export const reasonOf = (error: unknown): string =>
  typeof error === 'string' ? error : 'Something went wrong. Try again.';

type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

function invoke(command: string, args?: Record<string, unknown>): Promise<unknown> {
  const tauri = (window as Window & { __TAURI__?: { core?: { invoke?: Invoke } } }).__TAURI__;
  const call = tauri?.core?.invoke;
  return call === undefined
    ? Promise.reject(new Error('Not in the desktop app'))
    : call(command, args);
}
const run = async (command: string, args?: Record<string, unknown>): Promise<void> => {
  await invoke(command, args);
};
/** The app and this bundle are one build, so the answers have the shape written above. */
const ask = async <T>(command: string, args?: Record<string, unknown>): Promise<T> =>
  (await invoke(command, args)) as T;

export const desktopHost: AppHost = {
  startOptions: () => ask('start_options'),
  tools: () => ask('local_setup_options'),
  connect: (id) => ask('connect_ai_tool', { id }),
  cancelConnect: () => run('cancel_ai_connect'),
  begin: (plugins, keys) => run('begin_local_setup', { plugins, keys }),
  state: () => ask('local_server_state'),
  decide: (decision) => run('decide_local_setup', { decision }),
  retryServer: () => run('retry_local_server'),
  openSetUp: () => run('open_local_setup'),
  openLocal: (id) => (id === null ? run('start_local_server') : run('open_instance', { id })),
  openOutside: (what) => run('local_server_open', { what }),
  openLink: (url) => run('open_setup_link', { url }),
  join: (input) => ask('join_instance', { input }),
  signIn: (id) => run('start_sign_in', { id }),
  runnerPage: () => {
    window.location.assign('../runner.html');
  },
  listPage: () => {
    window.location.assign('../index.html');
  },
};
