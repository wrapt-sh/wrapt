/**
 * The Wrapt desktop app's bridge (ADR-0116, OS3h-2).
 *
 * In the desktop app every Wrapt runs in its own webview, and the app gives the page Tauri's
 * global. The page can call only the few commands its capability lists, and only from this
 * Wrapt's origin. Outside the desktop app there is no global, and nothing here does anything.
 */

type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>;

interface TauriGlobal {
  core?: { invoke?: unknown };
}

function invoker(): Invoke | null {
  const tauri = (window as Window & { __TAURI__?: TauriGlobal }).__TAURI__;
  const invoke = tauri?.core?.invoke;
  return typeof invoke === 'function' ? (invoke as Invoke) : null;
}

let switcher: Promise<boolean> | null = null;

/**
 * Whether the desktop app offers the list of Wrapts ("Switch Wrapt…"). Asked once per page load.
 * Desktop builds from before OS3h-2 answer `desktop_info` without `switcher` and have no
 * `show_switcher`, so they get no menu entry: the web app is served to whatever desktop version a
 * person runs.
 */
export function hasSwitcher(): Promise<boolean> {
  switcher ??= (async () => {
    const invoke = invoker();
    if (!invoke) return false;
    try {
      const info = await invoke('desktop_info');
      return (
        typeof info === 'object' &&
        info !== null &&
        (info as { switcher?: unknown }).switcher === true
      );
    } catch {
      return false;
    }
  })();
  return switcher;
}

/**
 * "Switch Wrapt…": the desktop app shows its list of Wrapts, and this page stays loaded behind it.
 * A refusal or a failure has nothing to tell the person: the menu just closes.
 */
export async function showSwitcher(): Promise<void> {
  const invoke = invoker();
  if (!invoke) return;
  try {
    await invoke('show_switcher');
  } catch {
    // Nothing to show.
  }
}

/**
 * The AI account a login becomes (OV3b-1 D6): one per tool for Claude Code and Codex, one per key
 * for OpenCode, whose stored API keys the app copies.
 */
export type LocalSetupAccount = 'claude' | 'codex' | 'opencode-anthropic' | 'opencode-openai';
/** One finishing step of a new Wrapt on this Mac, as the app's setup screen draws it (OV3b D10). */
export type LocalSetupStep = 'account' | 'worktrees' | `ai:${LocalSetupAccount}` | 'finish';
export type LocalSetupStepState = 'running' | 'done' | 'failed' | 'skipped';
/** The person's answer to a failed step, handed out once; `none` while there is none. */
export type LocalSetupDecision = 'retry' | 'skip' | 'none';

/** An AI login the app obtained on this Mac (D6): write-only, never logged or shown. */
export interface LocalSetupCredential {
  account: LocalSetupAccount;
  tool: 'claude' | 'codex' | 'opencode';
  provider: 'anthropic' | 'openai' | 'anthropic_api' | 'openai_api';
  credentialType: 'claude_oauth_token' | 'codex_auth_json' | 'anthropic_api_key' | 'openai_api_key';
  secret: string;
}

/** What the app asked before anything ran (`take_local_setup`, D10). */
export interface LocalSetupAnswers {
  /** The plugin ids chosen on the "What Wrapt includes" tiles. */
  plugins: string[];
  /** The Start card "Set up a new Wrapt on this Mac" was chosen in this run of the app (D3). */
  worktreesAcknowledged: boolean;
  credentials: LocalSetupCredential[];
}

/**
 * The commands of the hidden page `/setup/local` (OV3b D2, D10). The app grants them only to the
 * webview of the Wrapt on this Mac. A refusal or a failure of a report has nothing to tell anybody,
 * so it is swallowed; `take` and `decision` read a refusal as "nothing".
 */
export interface LocalSetupBridge {
  /** `take_local_setup`: the answers, once; `null` when there are none for this page. */
  take: () => Promise<LocalSetupAnswers | null>;
  /** `local_setup_step`: one step's state; `reason` only with `failed`. */
  step: (step: LocalSetupStep, state: LocalSetupStepState, reason?: string) => Promise<void>;
  /** `local_setup_decision`. */
  decision: () => Promise<LocalSetupDecision>;
  /** `local_setup_done`: the app brings this webview to the front at `/`. */
  done: () => Promise<void>;
}

/** The accounts Wrapt takes from the app, with the tool, provider and credential of each. */
const CREDENTIAL_KINDS: Readonly<
  Record<LocalSetupAccount, readonly [tool: string, provider: string, type: string]>
> = {
  claude: ['claude', 'anthropic', 'claude_oauth_token'],
  codex: ['codex', 'openai', 'codex_auth_json'],
  'opencode-anthropic': ['opencode', 'anthropic_api', 'anthropic_api_key'],
  'opencode-openai': ['opencode', 'openai_api', 'openai_api_key'],
};

const isAccount = (id: unknown): id is LocalSetupAccount =>
  typeof id === 'string' && Object.hasOwn(CREDENTIAL_KINDS, id);

function credentialOf(value: unknown): LocalSetupCredential | null {
  if (typeof value !== 'object' || value === null) return null;
  const { account, tool, provider, credentialType, secret } = value as Record<string, unknown>;
  if (typeof secret !== 'string' || secret === '') return null;
  // An app from before OV3b-1 names no account: its tool's one.
  const id = account === undefined && (tool === 'claude' || tool === 'codex') ? tool : account;
  if (!isAccount(id)) return null;
  const [kindTool, kindProvider, kindType] = CREDENTIAL_KINDS[id];
  if (kindTool !== tool || kindProvider !== provider || kindType !== credentialType) return null;
  return { account: id, tool, provider, credentialType, secret } as LocalSetupCredential;
}

function answersOf(value: unknown): LocalSetupAnswers | null {
  if (typeof value !== 'object' || value === null) return null;
  const { plugins, worktreesAcknowledged, credentials } = value as Record<string, unknown>;
  return {
    plugins: Array.isArray(plugins)
      ? plugins.filter((id): id is string => typeof id === 'string')
      : [],
    worktreesAcknowledged: worktreesAcknowledged === true,
    credentials: Array.isArray(credentials)
      ? credentials.flatMap((c) => {
          const credential = credentialOf(c);
          return credential === null ? [] : [credential];
        })
      : [],
  };
}

/** The bridge of `/setup/local`, or `null` outside the desktop app. */
export function localSetupBridge(): LocalSetupBridge | null {
  const invoke = invoker();
  if (!invoke) return null;
  return {
    take: async () => {
      try {
        return answersOf(await invoke('take_local_setup'));
      } catch {
        return null;
      }
    },
    step: async (step, state, reason) => {
      try {
        await invoke(
          'local_setup_step',
          reason === undefined ? { step, state } : { step, state, reason },
        );
      } catch {
        // The screen keeps what it showed.
      }
    },
    decision: async () => {
      try {
        const answer = await invoke('local_setup_decision');
        return answer === 'retry' || answer === 'skip' ? answer : 'none';
      } catch {
        return 'none';
      }
    },
    done: async () => {
      try {
        await invoke('local_setup_done');
      } catch {
        // Nothing more this page can do.
      }
    },
  };
}

/** Tests only: forget the answer of `hasSwitcher`. */
export function resetDesktopBridge(): void {
  switcher = null;
}
