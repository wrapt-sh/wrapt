import type { AdminUser, InviteView } from '@wrapt/api-client/platform';

/** One line of the Users table: a person, or an invite that is still open. */
export type UserRow =
  | { kind: 'user'; key: string; user: AdminUser }
  | { kind: 'invite'; key: string; invite: InviteView };

/** What the Onboarding cell shows (mockup `obOnboardingCell`; `not_required` is its `guest`). */
export type OnboardingKind =
  'done' | 'invited' | 'expired' | 'gated' | 'attention' | 'not_required';

/** The most addresses one invite request may carry. */
export const MAX_INVITE_EMAILS = 50;

/** The users, then the invites still open (pending or expired); closed invites are no rows. */
export function buildRows(users: readonly AdminUser[], invites: readonly InviteView[]): UserRow[] {
  return [
    ...users.map((user): UserRow => ({ kind: 'user', key: `u-${user.id}`, user })),
    ...invites
      .filter((invite) => invite.state === 'pending' || invite.state === 'expired')
      .map((invite): UserRow => ({ kind: 'invite', key: `i-${invite.id}`, invite })),
  ];
}

export function onboardingKind(row: UserRow): OnboardingKind {
  if (row.kind === 'invite') return row.invite.state === 'expired' ? 'expired' : 'invited';
  const { onboarding } = row.user;
  if (onboarding.state === 'pending') return 'gated';
  if (onboarding.state === 'not_required') return 'not_required';
  return onboarding.needs_attention ? 'attention' : 'done';
}

/** Whole hours until `iso`, rounded up, at least 1. */
export function hoursLeft(iso: string, now: number = Date.now()): number {
  return Math.max(1, Math.ceil((Date.parse(iso) - now) / 3_600_000));
}

/** The addresses of the textarea: split on commas, spaces, semicolons and new lines. */
export function parseEmails(text: string): string[] {
  const list = text
    .split(/[\s,;]+/)
    .map((part) => part.trim().toLowerCase())
    .filter(Boolean);
  return [...new Set(list)];
}
