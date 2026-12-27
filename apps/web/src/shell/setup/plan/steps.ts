import type { CredentialAccount, SetupPlan } from './plan';

export type SetupStepId =
  'account' | 'agents' | `ai:${CredentialAccount}` | 'payer' | 'invites' | 'finish';

export interface SetupStep {
  id: SetupStepId;
  title: string;
  /** A required step has no "Continue without it". */
  required: boolean;
}

/** The order in which the AI accounts are connected. */
export const ACCOUNT_ORDER: readonly CredentialAccount[] = [
  'claude',
  'codex',
  'opencode-anthropic',
  'opencode-openai',
];

/** The agent each account is for, as the screens name it. */
export const AGENT_NAME: Record<CredentialAccount, string> = {
  claude: 'Claude Code',
  codex: 'Codex',
  'opencode-anthropic': 'OpenCode',
  'opencode-openai': 'OpenCode',
};

/** What the list calls a step, in the browser and in the desktop app. */
export function stepTitle(id: SetupStepId): string {
  switch (id) {
    case 'account':
      return 'Setting up your Wrapt';
    case 'agents':
      return 'Turning on folders for agents';
    case 'payer':
      return 'Setting who pays for AI';
    case 'invites':
      return 'Inviting people';
    case 'finish':
      return 'Finishing';
    default:
      return `Connecting ${AGENT_NAME[id.slice('ai:'.length) as CredentialAccount]}`;
  }
}

/**
 * Whether the invites wait: the company pays, and it has no AI account yet. The server takes
 * "Company account" only with one, and the first invite only with who pays settled (ADR-0125).
 */
export const invitesWait = (
  plan: SetupPlan,
  accounts: readonly CredentialAccount[],
  companyAccount = false,
): boolean =>
  plan.use === 'team' &&
  plan.payer === 'company_account' &&
  accounts.length === 0 &&
  !companyAccount;

/**
 * What setup will do for these answers, in order. Review shows this list and the apply runs it,
 * so the two cannot differ.
 *
 * `accounts`: the AI accounts that have a credential to connect. `companyAccount`: the server
 * already has one that belongs to the company (a setup that was interrupted).
 */
export function setupSteps(
  plan: SetupPlan,
  accounts: readonly CredentialAccount[],
  companyAccount = false,
): SetupStep[] {
  const step = (id: SetupStepId, required = false): SetupStep => ({
    id,
    title: stepTitle(id),
    required,
  });
  const steps: SetupStep[] = [step('account', true)];
  if (plan.agents === 'folders' && plan.foldersAcknowledged) steps.push(step('agents'));
  for (const account of ACCOUNT_ORDER.filter((a) => accounts.includes(a))) {
    steps.push(step(`ai:${account}`));
  }
  if (plan.use === 'team' && !invitesWait(plan, accounts, companyAccount)) {
    if (plan.payer !== null) steps.push(step('payer'));
    if (plan.invites.length > 0) steps.push(step('invites'));
  }
  steps.push(step('finish', true));
  return steps;
}
