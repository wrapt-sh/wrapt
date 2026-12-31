/**
 * The answers of setup (ADR-0130 section 3): what the questions produce and the apply takes. This
 * folder asks the questions and calls no server, because the desktop app bundles it (OV6c).
 */

/** The version of the stored and handed-over plan. A reader refuses any other. */
export const PLAN_VERSION = 'wrapt-setup-plan.v1';

/** "How will you use Wrapt?": just me on this computer, just me always on, or my team. */
export type Use = 'solo' | 'always' | 'team';

/** Who pays for a team's AI accounts, in the server's words (`PATCH /admin/ai-payer`). */
export type Payer = 'company_account' | 'pooled_seats';

export interface PlanAccount {
  name: string;
  email: string;
  /** The team's name; empty for one person. */
  team: string;
  /** Signs in with the server's identity provider instead of a password. */
  viaProvider: boolean;
}

export interface SetupPlan {
  version: typeof PLAN_VERSION;
  /** `null` until the question is answered. */
  use: Use | null;
  /** The ids of the chosen plugins. The apply skips one the server does not list. */
  plugins: string[];
  /** In folders on this computer, or on computers added after setup. */
  agents: 'folders' | 'later';
  /**
   * The person went on beside the sentence that says what agents in folders can do, in this run
   * of setup. Never derived from the preset or from the server (ADR-0123, "OV3b amendment").
   */
  foldersAcknowledged: boolean;
  payer: Payer | null;
  /** The acceptance that "Pooled seats" needs was ticked. */
  payerAccepted: boolean;
  account: PlanAccount | null;
  /** The addresses to invite. */
  invites: string[];
}

/** An AI account that setup can connect. OpenCode runs on either API key (ADR-0118). */
export type CredentialAccount = 'claude' | 'codex' | 'opencode-anthropic' | 'opencode-openai';

const ACCOUNTS: readonly CredentialAccount[] = [
  'claude',
  'codex',
  'opencode-anthropic',
  'opencode-openai',
];

/** What must never be stored: it lives in memory, and only until its step is over. */
export interface SetupSecrets {
  /** The setup code, while the server has no administrator. */
  code: string;
  password: string;
  credentials: Partial<Record<CredentialAccount, string>>;
}

/** Basic, for everyone; none in a build without plugins. */
export const DEFAULT_PLUGINS: readonly string[] = __WRAPT_CORE__
  ? []
  : ['tasks', 'boards', 'notes'];

export const blankPlan = (): SetupPlan => ({
  version: PLAN_VERSION,
  use: null,
  plugins: [...DEFAULT_PLUGINS],
  agents: 'later',
  foldersAcknowledged: false,
  payer: null,
  payerAccepted: false,
  account: null,
  invites: [],
});

export const blankSecrets = (): SetupSecrets => ({ code: '', password: '', credentials: {} });

/**
 * The plan with another use. What belongs to the use goes with it: where agents work and its
 * acknowledgement, and for a team who pays and whom to invite.
 */
export function withUse(plan: SetupPlan, use: Use): SetupPlan {
  if (plan.use === use) return plan;
  return {
    ...plan,
    use,
    agents: use === 'solo' ? 'folders' : 'later',
    foldersAcknowledged: false,
    ...(use === 'team' ? {} : { payer: null, payerAccepted: false, invites: [] }),
  };
}

/** The person pressed Continue on a screen where the folders sentence stood. */
export const acknowledgeFolders = (plan: SetupPlan): SetupPlan =>
  plan.agents === 'folders' ? { ...plan, foldersAcknowledged: true } : plan;

/** The screens of setup, in no order; `flow.ts` orders them. */
export const SCREENS = [
  'start',
  'join',
  'code',
  'use',
  'elsewhere',
  'agents',
  'plugins',
  'ai',
  'account',
  'people',
  'review',
  'setup',
  'project',
  'done',
] as const;
export type ScreenId = (typeof SCREENS)[number];

/**
 * Answering the questions, setting up, set up with the first project still to come, or finished
 * with Done still open.
 */
const PHASES = ['asking', 'applying', 'applied', 'finished'] as const;
export type SetupPhase = (typeof PHASES)[number];

/** What outlives a reload of the page. It has no place for a secret. */
export interface SetupProgress {
  plan: SetupPlan;
  screen: ScreenId;
  phase: SetupPhase;
  /** The first project's name, typed but not saved yet (signing in again leaves the page). */
  projectName: string | null;
  /** Which AI accounts had a login pasted: their names only, to ask for them again. */
  pasted: CredentialAccount[];
}

type Fields = Record<string, unknown>;
const isFields = (value: unknown): value is Fields =>
  typeof value === 'object' && value !== null && !Array.isArray(value);
const isTextList = (value: unknown): value is string[] =>
  Array.isArray(value) && value.every((item) => typeof item === 'string');
const isOneOf = <T extends string>(all: readonly T[], value: unknown): value is T =>
  (all as readonly unknown[]).includes(value);

function parseAccount(value: unknown): PlanAccount | null | undefined {
  if (value === null) return null;
  if (!isFields(value)) return undefined;
  const { name, email, team, viaProvider } = value;
  if (typeof name !== 'string' || typeof email !== 'string' || typeof team !== 'string') {
    return undefined;
  }
  return typeof viaProvider === 'boolean' ? { name, email, team, viaProvider } : undefined;
}

/** Reads a plan from outside: the known fields, or `null` when the version or a type is wrong. */
export function parsePlan(value: unknown): SetupPlan | null {
  if (!isFields(value) || value['version'] !== PLAN_VERSION) return null;
  const { use, plugins, agents, foldersAcknowledged, payer, payerAccepted, invites } = value;
  const account = parseAccount(value['account']);
  if (
    !(use === null || isOneOf(['solo', 'always', 'team'] as const, use)) ||
    !isTextList(plugins) ||
    !isOneOf(['folders', 'later'] as const, agents) ||
    typeof foldersAcknowledged !== 'boolean' ||
    !(payer === null || isOneOf(['company_account', 'pooled_seats'] as const, payer)) ||
    typeof payerAccepted !== 'boolean' ||
    account === undefined ||
    !isTextList(invites)
  ) {
    return null;
  }
  return {
    version: PLAN_VERSION,
    use,
    plugins: [...plugins],
    agents,
    foldersAcknowledged,
    payer,
    payerAccepted,
    account,
    invites: [...invites],
  };
}

/**
 * The text to keep for a reload. The plan is rebuilt from its known fields, so nothing a caller
 * added by mistake, such as a secret, reaches storage.
 */
export function serializeProgress(progress: SetupProgress): string {
  const { screen, phase, projectName } = progress;
  const pasted = ACCOUNTS.filter((account) => progress.pasted.includes(account));
  return JSON.stringify({ plan: parsePlan(progress.plan), screen, phase, projectName, pasted });
}

export function parseProgress(text: string | null): SetupProgress | null {
  if (text === null) return null;
  let value: unknown;
  try {
    value = JSON.parse(text);
  } catch {
    return null;
  }
  if (!isFields(value)) return null;
  const plan = parsePlan(value['plan']);
  const { screen, phase, projectName, pasted } = value;
  if (plan === null || !isOneOf(SCREENS, screen) || !isOneOf(PHASES, phase)) return null;
  return {
    plan,
    screen,
    phase,
    projectName: typeof projectName === 'string' ? projectName : null,
    pasted: Array.isArray(pasted) ? ACCOUNTS.filter((account) => pasted.includes(account)) : [],
  };
}
