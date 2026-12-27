import { Input } from '@wrapt/ui';
import { useId, useState, type SubmitEvent } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import {
  AuthButton,
  AuthCard,
  AuthError,
  AuthField,
  AuthFine,
  AuthLink,
  AuthText,
} from './AuthCard';
import { AuthError as AuthFailure, completeReset, requestReset } from './auth-api';
import { tokenParam, useAuthOptions, useRemoveFragment } from './fragment';
import { PasswordField } from './PasswordField';
import { passwordProblemMessage } from './strength';

type Step = 'request' | 'sent' | 'set' | 'bad' | 'done';

export interface ResetPageProps {
  api: PlatformApi;
  location: LocationAdapter;
  /** Removes the token from the address bar. Defaults to `history.replaceState`. */
  replaceUrl?: (url: string) => void;
}

function problemText(error: unknown): string {
  if (error instanceof AuthFailure) {
    if (error.kind === 'throttled') return 'Too many attempts. Try again in a minute.';
    if (error.kind === 'network') return 'The server could not be reached. Check your connection.';
  }
  return 'Something went wrong. Try again.';
}

/**
 * `/reset`: ask for a link (the same answer for every address), then, from the mailed link
 * (`/reset#token=...`, read once and removed from the address), choose a new password.
 */
export function ResetPage({ api, location, replaceUrl }: ResetPageProps) {
  const ids = useId();
  const [token] = useState(() => tokenParam(location.hash));
  const [step, setStep] = useState<Step>(token === '' ? 'request' : 'set');
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [passwordError, setPasswordError] = useState<string>();
  const options = useAuthOptions(api);
  useRemoveFragment(location, replaceUrl);

  const name = options?.instance_name ?? 'Wrapt';
  const mail = options?.mail ?? true;

  const send = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(undefined);
    try {
      await requestReset(api, email.trim());
      setStep('sent');
    } catch (e) {
      setError(problemText(e));
    } finally {
      setBusy(false);
    }
  };

  const setNew = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(undefined);
    setPasswordError(undefined);
    try {
      await completeReset(api, { token, password });
      setStep('done');
    } catch (e) {
      if (e instanceof AuthFailure && e.kind === 'invalid_or_expired') setStep('bad');
      else if (e instanceof AuthFailure && e.kind === 'invalid_password') {
        setPasswordError(passwordProblemMessage(e.passwordCode));
      } else setError(problemText(e));
    } finally {
      setBusy(false);
    }
  };

  if (options === undefined) {
    return (
      <AuthCard>
        <p role="status" className="m-0 text-fg-2">
          Loading…
        </p>
      </AuthCard>
    );
  }

  const signInLink = (
    <AuthFine>
      <AuthLink href="/login">Back to sign in</AuthLink>
    </AuthFine>
  );

  switch (step) {
    case 'request':
      return (
        <AuthCard instanceName={name}>
          <AuthText title="Reset your password">
            Enter your email address. We send a link if the address has an account.
          </AuthText>
          <form
            noValidate
            onSubmit={(event) => {
              void send(event);
            }}
            className="flex flex-col gap-[18px]"
          >
            <AuthField id={`${ids}-email`} label="Email">
              <Input
                id={`${ids}-email`}
                type="email"
                autoComplete="username"
                value={email}
                placeholder="you@company.example"
                onChange={(event) => {
                  setEmail(event.target.value);
                }}
              />
            </AuthField>
            {error === undefined ? null : <AuthError>{error}</AuthError>}
            <AuthButton type="submit" disabled={busy || email.trim() === ''}>
              Send the link
            </AuthButton>
          </form>
          {signInLink}
        </AuthCard>
      );
    case 'sent':
      return mail ? (
        <AuthCard instanceName={name}>
          <AuthText title="Check your email">
            If <b>{email.trim()}</b> has an account, a reset link is on its way. This is the same
            answer for every address. The link works once.
          </AuthText>
          <AuthButton
            variant="default"
            onClick={() => {
              location.assign('/login');
            }}
          >
            Back to sign in
          </AuthButton>
          <AuthFine>
            Wrong address?{' '}
            <button
              type="button"
              className="font-medium text-accent hover:underline"
              onClick={() => {
                setStep('request');
              }}
            >
              Try again
            </button>
          </AuthFine>
        </AuthCard>
      ) : (
        <AuthCard instanceName={name}>
          <AuthText title="No email from this instance">
            This instance cannot send mail. Ask an admin for a reset link.
          </AuthText>
          <AuthButton
            variant="default"
            onClick={() => {
              location.assign('/login');
            }}
          >
            Back to sign in
          </AuthButton>
        </AuthCard>
      );
    case 'set':
      return (
        <AuthCard instanceName={name}>
          <AuthText title="Choose a new password">
            At least 12 characters, not a common one, and without your email name.
          </AuthText>
          <form
            noValidate
            onSubmit={(event) => {
              void setNew(event);
            }}
            className="flex flex-col gap-[18px]"
          >
            <PasswordField
              id={`${ids}-new`}
              label="New password"
              value={password}
              onChange={setPassword}
              {...(passwordError === undefined ? {} : { error: passwordError })}
            />
            {error === undefined ? null : <AuthError>{error}</AuthError>}
            <AuthButton type="submit" disabled={busy || password === ''}>
              Set the password
            </AuthButton>
          </form>
          <AuthFine>Setting it signs you out everywhere.</AuthFine>
        </AuthCard>
      );
    case 'bad':
      return (
        <AuthCard instanceName={name}>
          <AuthText title="This link has expired or was already used">
            Reset links work once and do not last long.
          </AuthText>
          <AuthButton
            onClick={() => {
              setPassword('');
              setStep('request');
            }}
          >
            Request a new link
          </AuthButton>
        </AuthCard>
      );
    case 'done':
      return (
        <AuthCard instanceName={name}>
          <AuthText title="Password set">
            Your password is changed. It signed you out everywhere, so sign in again with the new
            one.
          </AuthText>
          <AuthButton
            onClick={() => {
              location.assign('/login');
            }}
          >
            Sign in
          </AuthButton>
        </AuthCard>
      );
  }
}
