import { Input } from '@wrapt/ui';
import { useEffect, useId, useState, type SubmitEvent } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import {
  AuthButton,
  AuthCard,
  AuthDivider,
  AuthError,
  AuthField,
  AuthFine,
  AuthText,
  GoogleButton,
} from './AuthCard';
import { AuthError as AuthFailure, invitePassword } from './auth-api';
import {
  InviteNotPendingError,
  previewInvite,
  signedInEmail,
  startInvite,
  type InviteMethod,
  type InvitePreviewWithMethods,
} from './invite-api';
import { PasswordField } from './PasswordField';
import { Refusal, refusalForState, type RefusalKind } from './Refusal';
import { passwordProblemMessage } from './strength';

const TOKEN_PREFIX = 'hrn_inv_';

/** The token of `/invite#hrn_inv_...`, or `''`. It travels in the fragment so no server logs it. */
export function tokenFromHash(hash: string): string {
  const value = hash.startsWith('#') ? hash.slice(1) : hash;
  return value.startsWith(TOKEN_PREFIX) ? value : '';
}

type View =
  | { kind: 'loading' }
  | { kind: 'invite'; preview: InvitePreviewWithMethods }
  | { kind: 'refusal'; refusal: RefusalKind; email?: string; signedIn?: boolean }
  | { kind: 'error' };

export interface InvitePageProps {
  api: PlatformApi;
  location: LocationAdapter;
  /** Removes the token from the address bar. Defaults to `history.replaceState`. */
  replaceUrl?: (url: string) => void;
}

const ROLE_LABEL = { admin: 'Admin', member: 'Member', guest: 'Guest' } as const;

/**
 * `/invite#hrn_inv_...`: who invited the person, to which email and role, and the ways to join the
 * server enables: a password form and/or provider buttons. The token leaves the address bar as
 * soon as it is read.
 */
export function InvitePage({ api, location, replaceUrl }: InvitePageProps) {
  const [token] = useState(() => tokenFromHash(location.hash));
  const [view, setView] = useState<View>(() =>
    token === '' ? { kind: 'refusal', refusal: 'expired' } : { kind: 'loading' },
  );
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    if (location.hash !== '') {
      const clean = `${location.pathname}${location.search}`;
      if (replaceUrl) replaceUrl(clean);
      else window.history.replaceState(window.history.state, '', clean);
    }
  }, [location, replaceUrl]);

  useEffect(() => {
    if (token === '') return; // no token: the first view is already the expired refusal
    const controller = new AbortController();
    // A function call, so the checks after each await are not narrowed away.
    const isAborted = () => controller.signal.aborted;
    void (async () => {
      try {
        const preview = await previewInvite(api, token, controller.signal);
        if (isAborted()) return;
        if (preview === null) {
          setView({ kind: 'refusal', refusal: 'expired' });
          return;
        }
        const refusal = refusalForState(preview.state);
        if (refusal === null) {
          setView({ kind: 'invite', preview });
          return;
        }
        const email = refusal === 'used' ? await signedInEmail(api, controller.signal) : null;
        if (isAborted()) return;
        setView({
          kind: 'refusal',
          refusal,
          email: preview.email,
          signedIn: email !== null && email.toLowerCase() === preview.email.toLowerCase(),
        });
      } catch {
        if (!isAborted()) setView({ kind: 'error' });
      }
    })();
    return () => {
      controller.abort();
    };
  }, [api, token, attempt]);

  if (view.kind === 'loading') {
    return (
      <AuthCard>
        <p role="status" className="m-0 text-fg-2">
          Checking your invite…
        </p>
      </AuthCard>
    );
  }
  if (view.kind === 'error') {
    return (
      <AuthCard>
        <AuthText title="We could not check this invite">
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
  if (view.kind === 'refusal') {
    return (
      <Refusal
        kind={view.refusal}
        email={view.email}
        signedIn={view.signedIn === true}
        onGoogle={() => {
          location.assign('/auth/login');
        }}
        onOpenWrapt={() => {
          location.assign('/');
        }}
      />
    );
  }

  return (
    <InviteChoice
      api={api}
      location={location}
      token={token}
      preview={view.preview}
      onRefusal={(refusal, email) => {
        setView({ kind: 'refusal', refusal, email });
      }}
    />
  );
}

/** The refusal page for an invite error of `POST /auth/invite/password`, or `null`. */
function inviteRefusalFor(kind: AuthFailure['kind']): RefusalKind | null {
  switch (kind) {
    case 'invite_used':
      return 'used';
    case 'invite_revoked':
      return 'revoked';
    case 'invite_invalid':
    case 'invite_expired':
      return 'expired';
    default:
      return null;
  }
}

interface InviteChoiceProps {
  api: PlatformApi;
  location: LocationAdapter;
  token: string;
  preview: InvitePreviewWithMethods;
  onRefusal: (refusal: RefusalKind, email: string) => void;
}

/** The pending invite: the password form and/or the provider buttons the server lists. */
function InviteChoice({ api, location, token, preview, onRefusal }: InviteChoiceProps) {
  const ids = useId();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [displayName, setDisplayName] = useState('');
  const [password, setPassword] = useState('');
  const [passwordError, setPasswordError] = useState<string>();

  const guest = preview.role === 'guest';
  // `methods` is what the server enabled (OS6d); without it (an older server) it is Google alone.
  const methods = preview.methods;
  const hasPassword = methods?.some((m) => m.kind === 'password') === true;
  const providers: InviteMethod[] = methods?.filter((m) => m.kind === 'oidc') ?? [];

  const start = async (provider?: string) => {
    setBusy(true);
    setError(undefined);
    try {
      const url = await startInvite(api, token, undefined, provider);
      if (url === null) {
        onRefusal('expired', preview.email);
        return;
      }
      location.assign(url);
    } catch (e) {
      setBusy(false);
      const closed = e instanceof InviteNotPendingError ? refusalForState(e.state) : null;
      if (closed) onRefusal(closed, preview.email);
      else setError('Could not start the sign-in. Try again.');
    }
  };

  const join = async (event: SubmitEvent) => {
    event.preventDefault();
    if (busy) return;
    setBusy(true);
    setError(undefined);
    setPasswordError(undefined);
    try {
      const target = await invitePassword(api, {
        token,
        password,
        ...(displayName.trim() === '' ? {} : { display_name: displayName.trim() }),
      });
      location.assign(target);
    } catch (e) {
      setBusy(false);
      if (e instanceof AuthFailure) {
        if (e.kind === 'invalid_password') {
          setPasswordError(passwordProblemMessage(e.passwordCode));
          return;
        }
        const refusal = inviteRefusalFor(e.kind);
        if (refusal !== null) {
          onRefusal(refusal, preview.email);
          return;
        }
      }
      setError('Could not join. Try again.');
    }
  };

  let lead = __WRAPT_CORE__
    ? "Wrapt keeps the company's work with agents in one place."
    : "Wrapt keeps the company's work, meetings, customers and agents in one place.";
  if (methods !== undefined) {
    if (hasPassword && providers.length > 0) lead = 'Choose how you join.';
    else if (hasPassword) lead = 'Choose a password to join.';
    else lead = 'Continue with the account you were invited with.';
  }

  return (
    <AuthCard>
      <AuthText title={`${preview.invited_by_name} invited you to join Wrapt`}>{lead}</AuthText>
      <dl className="m-0 grid grid-cols-[100px_minmax(0,1fr)] items-center gap-x-3.5 gap-y-2 rounded-md bg-sunken p-3 text-md">
        <dt className="text-fg-2">Invited email</dt>
        <dd className="m-0 font-mono">{preview.email}</dd>
        <dt className="text-fg-2">Role</dt>
        <dd className="m-0">
          <span className="inline-flex h-5 items-center rounded-sm bg-sunken px-2 text-sm text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]">
            {ROLE_LABEL[preview.role]}
          </span>
        </dd>
      </dl>
      {hasPassword ? (
        <form
          noValidate
          onSubmit={(event) => {
            void join(event);
          }}
          className="flex flex-col gap-[18px]"
        >
          <AuthField id={`${ids}-name`} label="Display name">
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
          <AuthButton type="submit" disabled={busy || password === ''}>
            Join with a password
          </AuthButton>
        </form>
      ) : null}
      {hasPassword && providers.length > 0 ? <AuthDivider /> : null}
      {methods === undefined ? (
        <GoogleButton
          disabled={busy}
          onClick={() => {
            void start();
          }}
        >
          Continue with Google
        </GoogleButton>
      ) : providers.length > 0 ? (
        <div className="flex flex-col gap-2.5">
          {providers.map((provider, index) =>
            provider.slug === 'google' ? (
              <GoogleButton
                key={provider.slug}
                disabled={busy}
                {...(hasPassword ? { variant: 'default' as const } : {})}
                onClick={() => {
                  void start(provider.slug);
                }}
              >
                Continue with {provider.display_name}
              </GoogleButton>
            ) : (
              <AuthButton
                key={provider.slug}
                disabled={busy}
                variant={hasPassword || index > 0 ? 'default' : 'primary'}
                onClick={() => {
                  void start(provider.slug);
                }}
              >
                Continue with {provider.display_name}
              </AuthButton>
            ),
          )}
        </div>
      ) : null}
      {methods?.length === 0 ? (
        <AuthError>This workspace has no sign-in method turned on. Ask an administrator.</AuthError>
      ) : null}
      {error === undefined ? null : (
        <p role="alert" className="m-0 text-center text-sm text-bad-ink">
          {error}
        </p>
      )}
      <AuthFine>
        {guest
          ? 'That is all: guests are not asked to connect anything.'
          : 'Next, you will be asked to finish a short setup checklist.'}
      </AuthFine>
    </AuthCard>
  );
}
