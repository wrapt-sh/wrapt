import { Input } from '@wrapt/ui';
import { useId, useState, type SubmitEvent } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import {
  AuthAsk,
  AuthButton,
  AuthButtons,
  AuthCard,
  AuthError,
  AuthField,
  AuthFine,
  AuthLink,
  AuthText,
  GoogleButton,
} from './AuthCard';
import { AuthError as AuthFailure, requestSignup, type AuthOptions } from './auth-api';
import { useAuthOptions } from './fragment';
import { startUrl } from './LoginPage';

export interface SignupPageProps {
  api: PlatformApi;
  location: LocationAdapter;
}

function ClosedCard({ name }: { name: string }) {
  return (
    <AuthCard instanceName={name}>
      <AuthText title="Sign-up is closed">
        This {name} accepts new people by invitation only.
      </AuthText>
      <AuthAsk>Ask an admin for an invite.</AuthAsk>
    </AuthCard>
  );
}

function problemText(error: unknown): string {
  if (error instanceof AuthFailure) {
    if (error.kind === 'throttled') return 'Too many attempts. Try again in a minute.';
    if (error.kind === 'network') return 'The server could not be reached. Check your connection.';
  }
  return 'Something went wrong. Try again.';
}

/**
 * `/signup`: in `domain` or `approval` mode, an email form (the link it sends is the proof of the
 * address) when the emailed path exists, otherwise the provider buttons; `invite` and `closed`
 * show the refusal. The answer to a request is the same for every address.
 */
export function SignupPage({ api, location }: SignupPageProps) {
  const options = useAuthOptions(api);
  if (options === undefined) {
    return (
      <AuthCard>
        <p role="status" className="m-0 text-fg-2">
          Loading…
        </p>
      </AuthCard>
    );
  }
  if (options === null) {
    return (
      <AuthCard>
        <AuthText title="We could not load this page">
          The server could not be reached. Check your connection and try again.
        </AuthText>
        <AuthButton
          onClick={() => {
            location.replace(location.href);
          }}
        >
          Try again
        </AuthButton>
      </AuthCard>
    );
  }
  return <SignupCard api={api} location={location} options={options} />;
}

function SignupCard({ api, location, options }: SignupPageProps & { options: AuthOptions }) {
  const ids = useId();
  const name = options.instance_name;
  const [email, setEmail] = useState('');
  const [sent, setSent] = useState<string>();
  const [closed, setClosed] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  const send = async (address: string) => {
    setBusy(true);
    setError(undefined);
    try {
      await requestSignup(api, address);
      setSent(address);
    } catch (e) {
      if (e instanceof AuthFailure && e.kind === 'signup_closed') setClosed(true);
      else setError(problemText(e));
    } finally {
      setBusy(false);
    }
  };

  const open = options.signup === 'domain' || options.signup === 'approval';
  if (!open || closed) return <ClosedCard name={name} />;

  const haveAccount = (
    <AuthFine>
      Have an account? <AuthLink href="/login">Sign in</AuthLink>
    </AuthFine>
  );

  if (!options.signup_email) {
    if (options.providers.length === 0) return <ClosedCard name={name} />;
    return (
      <AuthCard instanceName={name}>
        <AuthText title={`Sign up for ${name}`}>
          Sign up with an account you already use. Your email is verified by the provider.
        </AuthText>
        <AuthButtons>
          {options.providers.map((provider) =>
            provider.preset === 'google' ? (
              <GoogleButton
                key={provider.slug}
                onClick={() => {
                  location.assign(startUrl(provider, undefined));
                }}
              >
                Sign up with {provider.display_name}
              </GoogleButton>
            ) : (
              <AuthButton
                key={provider.slug}
                variant="default"
                onClick={() => {
                  location.assign(startUrl(provider, undefined));
                }}
              >
                Sign up with {provider.display_name}
              </AuthButton>
            ),
          )}
        </AuthButtons>
        <AuthFine>No email is sent: the provider has already confirmed your address.</AuthFine>
        {haveAccount}
      </AuthCard>
    );
  }

  if (sent !== undefined) {
    return (
      <AuthCard instanceName={name}>
        <AuthText title="Check your email">
          If <b>{sent}</b> can sign up, a link is on its way. It works once, for 24 hours.
        </AuthText>
        {error === undefined ? null : <AuthError>{error}</AuthError>}
        <AuthFine>
          Nothing arrived after a minute?{' '}
          <button
            type="button"
            disabled={busy}
            className="font-medium text-accent hover:underline"
            onClick={() => {
              void send(sent);
            }}
          >
            Send it again
          </button>{' '}
          or{' '}
          <button
            type="button"
            className="font-medium text-accent hover:underline"
            onClick={() => {
              setSent(undefined);
              setError(undefined);
            }}
          >
            use another address
          </button>
          .
        </AuthFine>
      </AuthCard>
    );
  }

  return (
    <AuthCard instanceName={name}>
      <AuthText title={`Request access to ${name}`}>
        {options.signup === 'domain'
          ? 'Anyone with an email address in the company domain can join. Enter yours and we send a link to confirm it.'
          : 'Enter your email address and confirm it. An administrator then decides on your request.'}
      </AuthText>
      <form
        noValidate
        onSubmit={(event: SubmitEvent) => {
          event.preventDefault();
          if (!busy && email.trim() !== '') void send(email.trim());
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
      <AuthFine>
        If the address can sign up, the link arrives within a minute. It works once, for 24 hours.
      </AuthFine>
      {haveAccount}
    </AuthCard>
  );
}
