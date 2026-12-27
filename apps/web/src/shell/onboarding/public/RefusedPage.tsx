import type { InviteRetry } from '@wrapt/api-client/platform';
import { useEffect, useState } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import { AuthCard } from './AuthCard';
import { InviteNotPendingError, loadInviteRetry, signedInEmail, startInvite } from './invite-api';
import { Refusal, refusalForState, type RefusalKind } from './Refusal';

/** The `?reason=` values of `/login/refused` (ADR-0109 section 2). */
const REASONS: Record<string, RefusalKind> = {
  not_invited: 'not_invited',
  invite_invalid: 'expired',
  invite_expired: 'expired',
  invite_used: 'used',
  invite_revoked: 'revoked',
  wrong_account: 'wrong_account',
};

export function refusalFromSearch(search: string): { kind: RefusalKind; pendingHint: boolean } {
  const params = new URLSearchParams(search);
  const reason = params.get('reason') ?? '';
  return {
    kind: REASONS[reason] ?? 'not_invited',
    pendingHint: params.get('pending_invite') === '1',
  };
}

export interface RefusedPageProps {
  api: PlatformApi;
  location: LocationAdapter;
}

interface Context {
  /** The invite the retry cookie holds; `null` without a cookie. */
  retry: InviteRetry | null;
  /** The person is signed in as the invited email. */
  signedIn: boolean;
}

/**
 * `/login/refused?reason=`: why the sign-in was refused, served without a session. The invite
 * behind `wrong_account` and `invite_used` comes from the retry cookie.
 */
export function RefusedPage({ api, location }: RefusedPageProps) {
  // The reason is read once, from the URL the page was opened with.
  const [initial] = useState(() => refusalFromSearch(location.search));
  const [kind, setKind] = useState<RefusalKind>(initial.kind);
  const needsContext = initial.kind === 'wrong_account' || initial.kind === 'used';
  const [context, setContext] = useState<Context | undefined>(
    needsContext ? undefined : { retry: null, signedIn: false },
  );
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  useEffect(() => {
    if (!needsContext) return;
    const controller = new AbortController();
    void (async () => {
      const retry = await loadInviteRetry(api, controller.signal).catch(() => null);
      let signedIn = false;
      if (initial.kind === 'used' && retry) {
        const email = await signedInEmail(api, controller.signal);
        signedIn = email !== null && email.toLowerCase() === retry.email.toLowerCase();
      }
      if (!controller.signal.aborted) setContext({ retry, signedIn });
    })();
    return () => {
      controller.abort();
    };
  }, [api, initial.kind, needsContext]);

  if (!context) {
    return (
      <AuthCard>
        <p role="status" className="m-0 text-fg-2">
          Loading…
        </p>
      </AuthCard>
    );
  }

  const tryAnotherAccount = async () => {
    setBusy(true);
    setError(undefined);
    try {
      const url = await startInvite(api);
      if (url === null) {
        // The retry cookie is gone: only the invite link can start again.
        setContext({ retry: null, signedIn: false });
        setBusy(false);
        return;
      }
      location.assign(url);
    } catch (e) {
      setBusy(false);
      const closed = e instanceof InviteNotPendingError ? refusalForState(e.state) : null;
      if (closed) setKind(closed);
      else setError('Could not start the sign-in. Try again.');
    }
  };

  return (
    <Refusal
      kind={kind}
      email={context.retry?.email}
      role={context.retry?.role}
      pendingHint={initial.pendingHint}
      signedIn={context.signedIn}
      inviteUnknown={context.retry === null}
      busy={busy}
      error={error}
      onGoogle={() => {
        // The used page signs in through the server's login page; the wrong-account page starts
        // the invite's Google sign-in again.
        if (kind === 'used') location.assign('/auth/login');
        else void tryAnotherAccount();
      }}
      onOpenWrapt={() => {
        location.assign('/');
      }}
    />
  );
}
