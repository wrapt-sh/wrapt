import type { AiPayerChoice, FirstInviteItemId } from '@wrapt/api-client/platform';

/** The mockup's `FI_PAYERS`. */
export const PAYER_LABEL: Record<AiPayerChoice, string> = {
  company_account: 'Company account',
  pooled_seats: 'Pooled seats',
  bring_your_own: 'Everyone brings their own',
};

/** The line under each choice (the mockup's `fiPayerChoice`). */
export const PAYER_DETAIL: Record<AiPayerChoice, string> = {
  company_account:
    'Threads run on the organization seats the company owns. Nobody uses a personal account.',
  pooled_seats: 'People add accounts to a shared pool and threads borrow from it.',
  bring_your_own: 'Each person connects their own AI account.',
};

/** The acceptance a first pooled choice carries (ADR-0054); setup asks with the same words. */
export { PAYER_ACCEPT } from '@/shell/setup/plan/words';

/** What the server records with it (`SetAiPayer.acceptance`). */
export const PAYER_ACCEPT_REFERENCE = 'first-invite checklist';

export const PERSONAL_SEATS_NOTE =
  'Your own personal AI seats stay personal; they are never pooled unless you choose to pool them.';

/** The row titles of the checklist (the mockup's `fiChecklist`). */
export const ITEM_TITLE: Record<FirstInviteItemId, string> = {
  account: 'Account',
  address: 'Public HTTPS address',
  signin: 'Sign-in methods and sign-up mode',
  runners: 'Runners',
  ai: 'AI accounts: who pays',
  mail: 'Mail (optional)',
};

/** The Admin section each fixable row opens (`/admin/$section`). */
export const ITEM_SECTION: Partial<Record<FirstInviteItemId, string>> = {
  signin: 'signin',
  runners: 'threads.runners',
  mail: 'email',
};

/** The action label of a row that links to an Admin section. */
export const ITEM_ACTION: Partial<Record<FirstInviteItemId, string>> = {
  signin: 'Open Sign-in',
  runners: 'Acknowledge',
  mail: 'Set up mail',
};

/** `2 Dec 2026, 10:42`, the mockup's stamp. */
export function formatWhen(iso: string): string {
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return date.toLocaleString('en-GB', {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    hour: '2-digit',
    minute: '2-digit',
  });
}
