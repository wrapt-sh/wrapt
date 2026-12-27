import type { CredentialAccount, Payer, ScreenId, Use } from './plan';

/** Sentences that more than one screen, or the apply, says. */

/** The names of the screens, for the dots. */
export const SCREEN_LABEL: Record<ScreenId, string> = {
  start: 'Start',
  join: "Join your team's Wrapt",
  code: 'Setup code',
  use: 'How you will use it',
  elsewhere: 'Where Wrapt runs',
  agents: 'Where agents work',
  plugins: 'What it includes',
  ai: 'AI accounts',
  account: 'Your account',
  people: 'Sign-in and people',
  review: 'Review',
  setup: 'Setting up',
  project: 'Your first project',
  done: 'Done',
};

/**
 * The risk of agents in folders, beside the button that accepts it (ADR-0123, "OV3b amendment").
 * `here` is the computer: "this Mac".
 */
export const foldersSentence = (here: string): string =>
  `Agents work in folders on ${here} as you: they can read and change what your account can.`;

export const sleepSentence = (here: string): string =>
  `While ${here} sleeps, agents can't reach Wrapt.`;

export const USE_NAME: Record<Use, string> = {
  solo: 'Just me',
  always: 'Just me, always on',
  team: 'My team',
};

export const PAYER_NAME: Record<Payer, string> = {
  company_account: 'Company account',
  pooled_seats: 'Pooled seats',
};

/** What choosing pooled seats accepts (ADR-0054). The server records these words. */
export const PAYER_ACCEPT =
  "I accept that pooled accounts are shared by everyone on this Wrapt, under each provider's terms.";

export const INVITES_WAIT =
  'Invites wait for a company AI account. Go back and add one, or invite people later in Admin › Users.';

/** An account in a list: OpenCode's two keys say whose they are. */
export const ACCOUNT_LABEL: Record<CredentialAccount, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  'opencode-anthropic': 'OpenCode (Anthropic)',
  'opencode-openai': 'OpenCode (OpenAI)',
};

/** `Claude Code, Codex`, or an empty text for none. */
export const accountsText = (accounts: readonly CredentialAccount[]): string =>
  accounts.map((account) => ACCOUNT_LABEL[account]).join(', ');
