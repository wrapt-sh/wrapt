import type { InviteState, Role } from '@wrapt/api-client/platform';
import {
  AuthAsk,
  AuthButton,
  AuthButtons,
  AuthCard,
  AuthFine,
  AuthText,
  GoogleButton,
} from './AuthCard';

/** The five refusal pages of the mockup (`obPage` cases `expired`, `used`, `revoked`, `wrong`, `not-invited`). */
export type RefusalKind = 'expired' | 'used' | 'revoked' | 'wrong_account' | 'not_invited';

/** The refusal for a closed invite; `null` for a pending one. */
export function refusalForState(state: InviteState): RefusalKind | null {
  switch (state) {
    case 'expired':
      return 'expired';
    case 'redeemed':
      return 'used';
    case 'revoked':
      return 'revoked';
    case 'pending':
      return null;
  }
}

export interface RefusalProps {
  kind: RefusalKind;
  /** The invited email, when the invite is known (retry cookie or preview). */
  email?: string | undefined;
  role?: Role | undefined;
  /** `not_invited` only: the redirect said an invite may be waiting (`pending_invite=1`). */
  pendingHint?: boolean;
  /** `used` only: the person is signed in as the invited email. */
  signedIn?: boolean;
  /** `wrong_account` only: no retry cookie, so the invite is unknown. */
  inviteUnknown?: boolean;
  busy?: boolean;
  /** Shown under the buttons after a failed action. */
  error?: string | undefined;
  /** Google sign-in again (`wrong_account`) or from the used page. */
  onGoogle: () => void;
  onOpenWrapt: () => void;
}

function domainOf(email: string): string {
  return email.slice(email.lastIndexOf('@') + 1);
}

/** The refusal card for a reason. The copy is the mockup's, word for word. */
export function Refusal(props: RefusalProps) {
  const { kind, email, role, busy = false, error } = props;
  const failure =
    error === undefined ? null : (
      <p role="alert" className="m-0 text-center text-sm text-bad-ink">
        {error}
      </p>
    );
  switch (kind) {
    case 'expired':
      return (
        <AuthCard>
          <AuthText title="This invite link has expired">Invite links work for 24 hours.</AuthText>
          <AuthAsk>Ask an admin for a new one.</AuthAsk>
        </AuthCard>
      );
    case 'revoked':
      return (
        <AuthCard>
          <AuthText title="This invite was replaced or revoked">
            An admin sent you a newer link, or withdrew this one.
          </AuthText>
          <AuthAsk>Ask an admin for a new invite.</AuthAsk>
        </AuthCard>
      );
    case 'used':
      return (
        <AuthCard>
          <AuthText title="This invite link was already used">
            {props.signedIn === true && email !== undefined
              ? `You are signed in as ${email}. Your account is ready.`
              : 'Sign in with the Google account you were invited with.'}
          </AuthText>
          <AuthButtons>
            {props.signedIn === true ? (
              <AuthButton onClick={props.onOpenWrapt}>Open Wrapt</AuthButton>
            ) : (
              <GoogleButton disabled={busy} onClick={props.onGoogle}>
                Sign in
              </GoogleButton>
            )}
          </AuthButtons>
          {failure}
        </AuthCard>
      );
    case 'wrong_account': {
      if (email === undefined || props.inviteUnknown === true) {
        return (
          <AuthCard>
            <AuthText title="That Google account is not the one invited">
              Open your invite link again, and sign in with the Google account you were invited
              with.
            </AuthText>
          </AuthCard>
        );
      }
      const workspace = role === 'member' || role === 'admin';
      return (
        <AuthCard>
          <AuthText title="That Google account is not the one invited">
            This invite is for <b>{email}</b>, and you signed in with another account.
            {workspace ? ` Member invites need a Workspace account (${domainOf(email)}).` : ''}
          </AuthText>
          <AuthButtons>
            <GoogleButton disabled={busy} onClick={props.onGoogle}>
              Try another Google account
            </GoogleButton>
            <AuthFine>The link still works for the right account. Nothing was changed.</AuthFine>
          </AuthButtons>
          {failure}
        </AuthCard>
      );
    }
    case 'not_invited':
      return (
        <AuthCard>
          <AuthText title="You have not been invited yet">
            {props.pendingHint === true
              ? 'You may have an invite waiting: open the link you were sent, or ask for a new one.'
              : 'Wrapt is invite-only. Your Google account is not on the list.'}
          </AuthText>
          <AuthAsk>Ask an admin for an invite.</AuthAsk>
        </AuthCard>
      );
  }
}
