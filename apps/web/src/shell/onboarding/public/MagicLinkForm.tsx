import { Input } from '@wrapt/ui';
import { useId, useState, type ReactNode, type SubmitEvent } from 'react';
import type { PlatformApi } from '@/data/api';
import {
  AuthButton,
  AuthButtons,
  AuthCard,
  AuthError,
  AuthField,
  AuthFine,
  AuthNote,
  AuthText,
} from './AuthCard';
import { AuthError as AuthFailure, requestMagicLink } from './auth-api';

/**
 * The emailed sign-in link (ADR-0120 section 3, OS6i; mockup `magic-request` and `magic-sent`):
 * the address form, then "Check your email". The answer is the same for every address, so the
 * page never says whether an account exists; a throttled request looks the same too. Only a 404
 * (the method is off on this instance, never a fact about an address) and a failed call differ.
 */

type Step = 'request' | 'sent';

export interface MagicLinkFormProps {
  api: PlatformApi;
  /** The instance name beside the logo. */
  instanceName: string;
  /** A same-origin path to land on after sign-in. */
  ret?: string;
  /** Back to the other sign-in methods; the link is absent when there is nowhere to go. */
  onBack?: () => void;
  /** The fine print under the form (the sign-up line of the sign-in card). */
  footer?: ReactNode;
}

function problemText(error: unknown): string {
  if (error instanceof AuthFailure) {
    if (error.kind === 'not_found') return 'Email sign-in is not available on this instance.';
    if (error.kind === 'network') return 'The server could not be reached. Check your connection.';
  }
  return 'Something went wrong. Try again.';
}

/** A throttled answer is shown as an accepted one: the server never tells it apart either. */
function isAccepted(error: unknown): boolean {
  return error instanceof AuthFailure && error.kind === 'throttled';
}

export function MagicLinkForm({ api, instanceName, ret, onBack, footer }: MagicLinkFormProps) {
  const ids = useId();
  const [step, setStep] = useState<Step>('request');
  const [email, setEmail] = useState('');
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [again, setAgain] = useState(false);

  /** Asks for a link; true when the answer is the accepted one. */
  const ask = async (): Promise<boolean> => {
    setBusy(true);
    setError(undefined);
    try {
      await requestMagicLink(api, {
        email: email.trim(),
        ...(ret === undefined ? {} : { return: ret }),
      });
      return true;
    } catch (e) {
      if (isAccepted(e)) return true;
      setError(problemText(e));
      return false;
    } finally {
      setBusy(false);
    }
  };

  const send = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy || email.trim() === '') return;
    if (await ask()) {
      setAgain(false);
      setStep('sent');
    }
  };

  const resend = async () => {
    if (busy) return;
    setAgain(false);
    if (await ask()) setAgain(true);
  };

  if (step === 'sent') {
    return (
      <AuthCard instanceName={instanceName}>
        <AuthText title="Check your email">
          If <b>{email.trim()}</b> has an account, a sign-in link is on its way. This is the same
          answer for every address. The link works for 15 minutes and once. Open it in this browser,
          the one that asked for it.
        </AuthText>
        {again ? (
          <AuthNote role="status">
            If the address has an account, a new link is on its way.
          </AuthNote>
        ) : null}
        {error === undefined ? null : <AuthError>{error}</AuthError>}
        <AuthButton
          variant="default"
          disabled={busy}
          onClick={() => {
            void resend();
          }}
        >
          Send it again
        </AuthButton>
        <AuthFine>
          <button
            type="button"
            className="font-medium text-accent hover:underline"
            onClick={() => {
              setError(undefined);
              setStep('request');
            }}
          >
            Use a different address
          </button>
        </AuthFine>
      </AuthCard>
    );
  }

  return (
    <AuthCard instanceName={instanceName}>
      <AuthText title="Email me a sign-in link">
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
      {onBack === undefined ? null : (
        <AuthFine>
          <button
            type="button"
            className="font-medium text-accent hover:underline"
            onClick={onBack}
          >
            Back to sign-in
          </button>
        </AuthFine>
      )}
      {footer}
    </AuthCard>
  );
}

export interface MagicLinkButtonProps {
  onClick: () => void;
}

/** The quiet "Email me a sign-in link" button under the other methods (mockup `.btn.ghost`). */
export function MagicLinkButton({ onClick }: MagicLinkButtonProps) {
  return (
    <AuthButtons>
      <AuthButton variant="ghost" onClick={onClick}>
        Email me a sign-in link
      </AuthButton>
    </AuthButtons>
  );
}
