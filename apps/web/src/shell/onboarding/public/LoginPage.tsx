import { Input } from '@wrapt/ui';
import { useEffect, useId, useRef, useState, type SubmitEvent } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import {
  AuthAsk,
  AuthButton,
  AuthButtons,
  AuthCard,
  AuthDivider,
  AuthError,
  AuthField,
  AuthFine,
  AuthLink,
  AuthNote,
  AuthText,
  GoogleButton,
} from './AuthCard';
import {
  AuthError as AuthFailure,
  getOptions,
  signIn,
  signInLocal,
  type AuthOptions,
  type AuthProvider,
} from './auth-api';
import { MagicLinkButton, MagicLinkForm } from './MagicLinkForm';
import { PasskeyButton } from './PasskeyButton';
import { passkeysAvailable } from '@/shell/account/passkeys/webauthn';

/**
 * The path `?return=` names, only when it is a same-origin path: one leading `/`, not `//` and
 * not `/\` (a browser reads both as another host). `undefined` otherwise.
 */
export function returnPathFrom(search: string): string | undefined {
  const value = new URLSearchParams(search).get('return');
  if (value === null || !value.startsWith('/')) return undefined;
  if (value.startsWith('//') || value.startsWith('/\\')) return undefined;
  return value;
}

/** A provider's start path with the `return` kept. */
export function startUrl(provider: AuthProvider, ret: string | undefined): string {
  if (ret === undefined) return provider.start_path;
  const join = provider.start_path.includes('?') ? '&' : '?';
  return `${provider.start_path}${join}return=${encodeURIComponent(ret)}`;
}

type View = { kind: 'loading' } | { kind: 'error' } | { kind: 'ready'; options: AuthOptions };

export interface LoginPageProps {
  api: PlatformApi;
  location: LocationAdapter;
}

const SETUP_UNFINISHED = 'Setup is not finished. Sign in as the administrator to continue.';

function waitText(seconds: number): string {
  if (seconds <= 60) return 'a minute';
  return `${String(Math.ceil(seconds / 60))} minutes`;
}

/**
 * `/login`: exactly the sign-in methods `GET /auth/options` lists (mockup `obSignin`): provider
 * buttons, the password form, or both with a divider; a lone provider is continued to by itself.
 */
export function LoginPage({ api, location }: LoginPageProps) {
  const [view, setView] = useState<View>({ kind: 'loading' });
  const [attempt, setAttempt] = useState(0);
  const [localFailed, setLocalFailed] = useState(false);
  const ret = returnPathFrom(location.search);

  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const options = await getOptions(api, controller.signal);
        if (!controller.signal.aborted) setView({ kind: 'ready', options });
      } catch {
        if (!controller.signal.aborted) setView({ kind: 'error' });
      }
    })();
    return () => {
      controller.abort();
    };
  }, [api, attempt]);

  if (view.kind === 'loading') return <LoadingCard />;
  if (view.kind === 'error') {
    return (
      <AuthCard>
        <AuthText title="We could not load the sign-in page">
          The server could not be reached. Check your connection and try again.
        </AuthText>
        <AuthButton
          onClick={() => {
            setView({ kind: 'loading' });
            setAttempt((n) => n + 1);
          }}
        >
          Try again
        </AuthButton>
      </AuthCard>
    );
  }
  const { options } = view;
  if (options.setup === 'pending' && !options.admin_exists) {
    // A fresh instance never shows a sign-in page: the setup flow is the entry (plan D2).
    return <ToSetup location={location} />;
  }
  if (options.local_sign_in === true && !localFailed) {
    return (
      <LocalSignIn
        api={api}
        location={location}
        ret={ret}
        onFailed={() => {
          setLocalFailed(true);
        }}
      />
    );
  }
  return <SignInCard api={api} location={location} options={options} ret={ret} />;
}

function LoadingCard() {
  return (
    <AuthCard>
      <p role="status" className="m-0 text-fg-2">
        Loading…
      </p>
    </AuthCard>
  );
}

/** Setup is pending and nobody is admin: on to `/setup`, replacing this page in history. */
function ToSetup({ location }: { location: LocationAdapter }) {
  useEffect(() => {
    location.replace('/setup');
  }, [location]);
  return <LoadingCard />;
}

interface LocalSignInProps {
  api: PlatformApi;
  location: LocationAdapter;
  ret: string | undefined;
  onFailed: () => void;
}

/**
 * Local mode on this computer (plan D7): the person is signed in at once, with no form, and sent
 * to where they were going. A refusal shows the normal sign-in page.
 */
function LocalSignIn({ api, location, ret, onFailed }: LocalSignInProps) {
  // One post, even when the effect runs twice in development.
  const started = useRef(false);
  useEffect(() => {
    if (started.current) return;
    started.current = true;
    void (async () => {
      try {
        location.assign(await signInLocal(api, ret === undefined ? {} : { return: ret }));
      } catch {
        onFailed();
      }
    })();
  }, [api, location, ret, onFailed]);
  return <LoadingCard />;
}

interface SignInCardProps extends LoginPageProps {
  options: AuthOptions;
  ret: string | undefined;
}

function SignInCard({ api, location, options, ret }: SignInCardProps) {
  const name = options.instance_name;
  const { providers, password } = options;
  // OS6h: the passkey button needs the option on and a browser that can run it. With it on, a lone
  // provider is not continued to by itself: the person may want the passkey.
  const passkey = options.passkey === true && passkeysAvailable();
  // The emailed link is a sign-in method like the others (OS6i, plan decision 16): a lone provider
  // is not continued to by itself when it is on, and it alone is still a configured instance.
  const magic = options.magic_link;
  const soleProvider =
    !password && !passkey && !magic && providers.length === 1 ? providers[0] : undefined;
  const continued = useRef(false);
  // `?link=1` (the "email me a new link" buttons of the link pages) opens the form at once.
  const [linkOpen, setLinkOpen] = useState(() => new URLSearchParams(location.search).has('link'));

  useEffect(() => {
    if (soleProvider === undefined || continued.current) return;
    continued.current = true;
    location.assign(startUrl(soleProvider, ret));
  }, [soleProvider, location, ret]);

  if (!password && !passkey && !magic && providers.length === 0) {
    return (
      <AuthCard instanceName={name}>
        <AuthText title="Sign-in is not configured">
          No sign-in method is enabled. An administrator turns one on in the server&apos;s
          configuration or in the sign-in settings, then reloads this page.
        </AuthText>
      </AuthCard>
    );
  }

  const setupNote =
    options.setup === 'pending' && options.admin_exists ? (
      <AuthAsk>{SETUP_UNFINISHED}</AuthAsk>
    ) : null;
  const footer = signupFooter(options);

  if (magic && (linkOpen || (!password && !passkey && providers.length === 0))) {
    return (
      <MagicLinkForm
        api={api}
        instanceName={name}
        {...(ret === undefined ? {} : { ret })}
        {...(password || passkey || providers.length > 0
          ? {
              onBack: () => {
                setLinkOpen(false);
              },
            }
          : {})}
        footer={footer}
      />
    );
  }

  if (soleProvider !== undefined) {
    return (
      <AuthCard instanceName={name}>
        <AuthText title={`Taking you to ${soleProvider.display_name}…`}>
          {soleProvider.display_name} is the only way to sign in to {name}, so there is nothing to
          choose. You are sent there on their own.
        </AuthText>
        {setupNote}
        <div className="flex flex-col gap-1.5">
          <div className="h-1 overflow-hidden rounded-full bg-line">
            <i className="block h-full w-2/5 animate-pulse rounded-[inherit] bg-accent" />
          </div>
        </div>
        <AuthButtons>
          <ProviderButton provider={soleProvider} label="Continue" ret={ret} location={location} />
        </AuthButtons>
        <AuthFine>
          Not your account? Use another way: an admin can turn on more sign-in methods.
        </AuthFine>
        {footer}
      </AuthCard>
    );
  }

  return (
    <AuthCard instanceName={name}>
      <AuthText title={`Sign in to ${name}`}>
        {password && providers.length === 0
          ? 'Use the email address and password of your account.'
          : 'Choose how you sign in.'}
      </AuthText>
      {setupNote}
      {providers.length === 0 && !passkey ? null : (
        <AuthButtons>
          {providers.map((provider) => (
            <ProviderButton
              key={provider.slug}
              provider={provider}
              label={`Sign in with ${provider.display_name}`}
              ret={ret}
              location={location}
              plain={provider.preset !== 'google'}
            />
          ))}
          {passkey ? <PasskeyButton api={api} location={location} ret={ret} /> : null}
        </AuthButtons>
      )}
      {password && (providers.length > 0 || passkey) ? <AuthDivider /> : null}
      {password ? (
        <PasswordForm api={api} location={location} mail={options.mail} ret={ret} />
      ) : null}
      {magic ? (
        <MagicLinkButton
          onClick={() => {
            setLinkOpen(true);
          }}
        />
      ) : null}
      {footer}
    </AuthCard>
  );
}

function signupFooter(options: AuthOptions) {
  const { signup, signup_email: viaEmail, providers } = options;
  if (signup === 'domain' || signup === 'approval') {
    if (viaEmail) {
      return (
        <AuthFine>
          No account? <AuthLink href="/signup">Request access</AuthLink>
        </AuthFine>
      );
    }
    if (providers.length > 0) {
      return <AuthFine>No account? Use a provider above to sign up.</AuthFine>;
    }
  }
  return <AuthFine>Accounts are by invitation. Ask an admin for an invite.</AuthFine>;
}

interface ProviderButtonProps {
  provider: AuthProvider;
  label: string;
  ret: string | undefined;
  location: LocationAdapter;
  /** A provider other than Google: the quiet button without the letter. */
  plain?: boolean;
}

function ProviderButton({ provider, label, ret, location, plain = false }: ProviderButtonProps) {
  const go = () => {
    location.assign(startUrl(provider, ret));
  };
  if (plain) {
    return (
      <AuthButton variant="default" onClick={go}>
        {label}
      </AuthButton>
    );
  }
  return <GoogleButton onClick={go}>{label}</GoogleButton>;
}

interface PasswordFormProps {
  api: PlatformApi;
  location: LocationAdapter;
  mail: boolean;
  ret: string | undefined;
}

function PasswordForm({ api, location, mail, ret }: PasswordFormProps) {
  const ids = useId();
  const [email, setEmail] = useState('');
  const [password, setPassword] = useState('');
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<AuthFailure>();
  const [throttledUntil, setThrottledUntil] = useState(0);
  const [now, setNow] = useState(() => Date.now());

  // While throttled the button stays off; this re-enables it when the wait is over.
  useEffect(() => {
    if (throttledUntil <= Date.now()) return;
    // A little past the end: a timer may fire a millisecond early.
    const timer = window.setTimeout(
      () => {
        setNow(Date.now());
      },
      throttledUntil - Date.now() + 50,
    );
    return () => {
      window.clearTimeout(timer);
    };
  }, [throttledUntil]);

  const throttled = throttledUntil > now;
  const submit = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy || throttled) return;
    setBusy(true);
    setFailure(undefined);
    try {
      const target = await signIn(api, {
        email: email.trim(),
        password,
        ...(ret === undefined ? {} : { return: ret }),
      });
      location.assign(target);
    } catch (error) {
      setBusy(false);
      const failed =
        error instanceof AuthFailure ? error : new AuthFailure({ kind: 'other', status: 0 });
      setFailure(failed);
      if (failed.kind === 'throttled') {
        const until = Date.now() + (failed.retryAfterSeconds ?? 60) * 1000;
        setThrottledUntil(until);
        setNow(Date.now());
      }
    }
  };

  const wrong = failure?.kind === 'invalid_credentials';
  const errorId = `${ids}-error`;
  return (
    <form
      noValidate
      onSubmit={(event) => {
        void submit(event);
      }}
      className="flex flex-col gap-[18px]"
    >
      <AuthField id={`${ids}-email`} label="Email">
        <Input
          id={`${ids}-email`}
          type="email"
          autoComplete="username"
          value={email}
          onChange={(event) => {
            setEmail(event.target.value);
          }}
        />
      </AuthField>
      <AuthField
        id={`${ids}-password`}
        label="Password"
        aside={
          mail ? (
            <AuthLink href="/reset">Forgot password?</AuthLink>
          ) : (
            <span className="text-fg-2">Ask an admin for a reset link</span>
          )
        }
      >
        <Input
          id={`${ids}-password`}
          type="password"
          autoComplete="current-password"
          value={password}
          onChange={(event) => {
            setPassword(event.target.value);
          }}
          {...(wrong ? { 'aria-invalid': true, 'aria-describedby': errorId } : {})}
        />
      </AuthField>
      {failureNotice(failure, throttled, errorId)}
      <AuthButton type="submit" disabled={busy || throttled}>
        Sign in
      </AuthButton>
    </form>
  );
}

function failureNotice(failure: AuthFailure | undefined, throttled: boolean, errorId: string) {
  if (failure === undefined) return null;
  switch (failure.kind) {
    case 'invalid_credentials':
      return <AuthError id={errorId}>The email address or password is not right.</AuthError>;
    case 'throttled':
      return throttled ? (
        <AuthNote tone="warn" role="alert">
          Too many attempts. Try again in {waitText(failure.retryAfterSeconds ?? 60)}.
        </AuthNote>
      ) : null;
    case 'network':
      return <AuthError>The server could not be reached. Check your connection.</AuthError>;
    default:
      return <AuthError>Something went wrong. Try again.</AuthError>;
  }
}
