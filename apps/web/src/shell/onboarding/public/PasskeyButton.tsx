import { Icon } from '@wrapt/ui';
import { Key } from 'lucide-react';
import { useState } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import {
  finishAuthentication,
  PasskeyError,
  startAuthentication,
} from '@/shell/account/passkeys/passkey-api';
import { getPasskey } from '@/shell/account/passkeys/webauthn';
import { AuthButton, AuthError, AuthNote } from './AuthCard';

export interface PasskeyButtonProps {
  api: PlatformApi;
  location: LocationAdapter;
  /** The same-origin path to come back to after signing in. */
  ret: string | undefined;
}

function waitText(seconds: number): string {
  return seconds <= 60 ? 'a minute' : `${String(Math.ceil(seconds / 60))} minutes`;
}

type Failure = { kind: 'failed' } | { kind: 'throttled'; seconds: number } | { kind: 'network' };

/**
 * "Sign in with a passkey" (OS6h, plan P3; mockup `obSignin`). No email is typed: the browser lists
 * the person's passkeys and the server learns who they are from the one they pick. The note
 * after a failure is the same for a wrong, unknown or cancelled passkey.
 */
export function PasskeyButton({ api, location, ret }: PasskeyButtonProps) {
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Failure>();

  const signIn = async () => {
    if (busy) return;
    setBusy(true);
    setFailure(undefined);
    try {
      const { challenge_id, options } = await startAuthentication(api);
      const credential = await getPasskey(options);
      const target = await finishAuthentication(api, {
        challenge_id,
        credential,
        ...(ret === undefined ? {} : { return: ret }),
      });
      location.assign(target);
    } catch (error) {
      setBusy(false);
      if (error instanceof PasskeyError && error.kind === 'throttled') {
        setFailure({ kind: 'throttled', seconds: error.retryAfterSeconds ?? 60 });
      } else if (error instanceof PasskeyError && error.kind === 'network') {
        setFailure({ kind: 'network' });
      } else {
        setFailure({ kind: 'failed' });
      }
    }
  };

  return (
    <>
      {failure?.kind === 'failed' ? (
        <AuthError>That passkey did not work. Try again or use another way.</AuthError>
      ) : null}
      {failure?.kind === 'throttled' ? (
        <AuthNote tone="warn" role="alert">
          Too many attempts. Try again in {waitText(failure.seconds)}.
        </AuthNote>
      ) : null}
      {failure?.kind === 'network' ? (
        <AuthError>The server could not be reached. Check your connection.</AuthError>
      ) : null}
      <AuthButton
        variant="default"
        disabled={busy}
        onClick={() => {
          void signIn();
        }}
      >
        <Icon icon={Key} size={14} />
        Sign in with a passkey
      </AuthButton>
    </>
  );
}
