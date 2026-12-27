import { Input } from '@wrapt/ui';
import { useId, useState, type SubmitEvent } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import {
  AuthAsk,
  AuthButton,
  AuthCard,
  AuthError,
  AuthField,
  AuthFine,
  AuthLink,
  AuthText,
} from './AuthCard';
import { AuthError as AuthFailure, confirmSignup } from './auth-api';
import { tokenParam, useAuthOptions, useRemoveFragment } from './fragment';
import { PasswordField } from './PasswordField';
import { passwordProblemMessage } from './strength';

export interface SignupConfirmPageProps {
  api: PlatformApi;
  location: LocationAdapter;
  /** Removes the token from the address bar. Defaults to `history.replaceState`. */
  replaceUrl?: (url: string) => void;
}

type Outcome = 'form' | 'pending' | 'expired' | 'closed';

/**
 * `/signup/confirm#token=...`: the mailed link. Domain mode: a name and a password, then signed
 * in. Approval mode: one Confirm, then the pending card. The token leaves the address at once.
 */
export function SignupConfirmPage({ api, location, replaceUrl }: SignupConfirmPageProps) {
  const ids = useId();
  const [token] = useState(() => tokenParam(location.hash));
  const [outcome, setOutcome] = useState<Outcome>('form');
  const [displayName, setDisplayName] = useState('');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [passwordError, setPasswordError] = useState<string>();
  const options = useAuthOptions(api);
  useRemoveFragment(location, replaceUrl);

  if (options === undefined) {
    return (
      <AuthCard>
        <p role="status" className="m-0 text-fg-2">
          Loading…
        </p>
      </AuthCard>
    );
  }
  const name = options?.instance_name ?? 'Wrapt';
  const mode = options?.signup;

  const closedCard = (
    <AuthCard instanceName={name}>
      <AuthText title="Sign-up is closed">
        This {name} accepts new people by invitation only.
      </AuthText>
      <AuthAsk>Ask an admin for an invite.</AuthAsk>
    </AuthCard>
  );
  if (outcome === 'closed' || mode === 'invite' || mode === 'closed') return closedCard;

  if (outcome === 'pending') {
    return (
      <AuthCard instanceName={name}>
        <AuthText title="Your request was sent">
          An administrator will decide on it. Nothing more is needed from you, and we email you when
          it is decided. If you sign in again before then, you see this page.
        </AuthText>
        <AuthAsk>Waiting for approval.</AuthAsk>
      </AuthCard>
    );
  }
  if (token === '' || outcome === 'expired') {
    return (
      <AuthCard instanceName={name}>
        <AuthText
          title={
            outcome === 'expired'
              ? 'This link has expired or was already used'
              : 'Open the link from your email'
          }
        >
          {outcome === 'expired'
            ? 'Confirmation links work once and do not last long.'
            : 'This page needs the link we sent you. Open it from your email, or ask for a new one.'}
        </AuthText>
        <AuthButton
          onClick={() => {
            location.assign('/signup');
          }}
        >
          Request a new link
        </AuthButton>
      </AuthCard>
    );
  }

  const domain = mode === 'domain';
  const submit = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(undefined);
    setPasswordError(undefined);
    try {
      const result = await confirmSignup(api, {
        token,
        ...(domain ? { password } : {}),
        ...(domain && displayName.trim() !== '' ? { display_name: displayName.trim() } : {}),
      });
      if (result.kind === 'signed_in') location.assign(result.redirect);
      else setOutcome('pending');
    } catch (e) {
      if (e instanceof AuthFailure && e.kind === 'invalid_or_expired') setOutcome('expired');
      else if (e instanceof AuthFailure && e.kind === 'signup_closed') setOutcome('closed');
      else if (e instanceof AuthFailure && e.kind === 'invalid_password') {
        setPasswordError(passwordProblemMessage(e.passwordCode));
      } else if (e instanceof AuthFailure && e.kind === 'throttled') {
        setError('Too many attempts. Try again in a minute.');
      } else setError('Something went wrong. Try again.');
    } finally {
      setBusy(false);
    }
  };

  return (
    <AuthCard instanceName={name}>
      {domain ? (
        <AuthText title="Choose a password">
          Your address is confirmed. Choose a name and a password: at least 12 characters, not a
          common one, and without your email name.
        </AuthText>
      ) : (
        <AuthText title="Confirm your address">
          Your address is verified once you confirm. An administrator then reviews your request.
        </AuthText>
      )}
      <form
        noValidate
        onSubmit={(event) => {
          void submit(event);
        }}
        className="flex flex-col gap-[18px]"
      >
        {domain ? (
          <>
            <AuthField id={`${ids}-name`} label="Name">
              <Input
                id={`${ids}-name`}
                type="text"
                autoComplete="name"
                maxLength={100}
                value={displayName}
                onChange={(event) => {
                  setDisplayName(event.target.value);
                }}
              />
            </AuthField>
            <PasswordField
              id={`${ids}-password`}
              label="Password"
              value={password}
              onChange={setPassword}
              {...(passwordError === undefined ? {} : { error: passwordError })}
            />
          </>
        ) : null}
        {error === undefined ? null : <AuthError>{error}</AuthError>}
        <AuthButton type="submit" disabled={busy || (domain && password === '')}>
          {domain ? 'Create the account' : 'Confirm'}
        </AuthButton>
      </form>
      <AuthFine>
        Have an account? <AuthLink href="/login">Sign in</AuthLink>
      </AuthFine>
    </AuthCard>
  );
}
