import { Icon } from '@wrapt/ui';
import { Key } from 'lucide-react';
import { useState } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import { finishStepUp, PasskeyError, startStepUp } from '@/shell/account/passkeys/passkey-api';
import { getPasskey } from '@/shell/account/passkeys/webauthn';
import {
  AuthButton,
  AuthCard,
  AuthError,
  AuthFine,
  AuthLink,
  AuthNote,
  AuthPage,
  AuthText,
} from './AuthCard';
import { returnPathFrom } from './LoginPage';

export { CONFIRM_PATH } from './public-paths';

/** A same-origin path (one leading `/`, not `//` or `/\`); `/` for anything else. */
export function localPath(value: string): string {
  if (!value.startsWith('/') || value.startsWith('//') || value.startsWith('/\\')) return '/';
  return value;
}

export interface PasskeyConfirmPageProps {
  api: PlatformApi;
  location: LocationAdapter;
}

type State =
  | { kind: 'idle' }
  | { kind: 'waiting' }
  | { kind: 'failed' }
  | { kind: 'throttled'; seconds: number }
  | { kind: 'network' };

function waitText(seconds: number): string {
  return seconds <= 60 ? 'a minute' : `${String(Math.ceil(seconds / 60))} minutes`;
}

/**
 * `/login/confirm?return=`: the step-up with a passkey (OS6h, plan P16; mockup `confirm-passkey`).
 * The server sends a person who has a passkey here instead of to the password page; a good
 * confirmation follows the server's redirect (so the CLI and desktop authorize routes carry on).
 * "Use another way" is today's password and provider confirmation.
 */
export function PasskeyConfirmPage({ api, location }: PasskeyConfirmPageProps) {
  const ret = returnPathFrom(location.search);
  const [state, setState] = useState<State>({ kind: 'idle' });

  const confirm = async () => {
    if (state.kind === 'waiting') return;
    setState({ kind: 'waiting' });
    try {
      const { challenge_id, options } = await startStepUp(api);
      const credential = await getPasskey(options);
      const target = await finishStepUp(api, {
        challenge_id,
        credential,
        ...(ret === undefined ? {} : { return: ret }),
      });
      location.assign(localPath(target));
    } catch (error) {
      if (error instanceof PasskeyError && error.kind === 'throttled') {
        setState({ kind: 'throttled', seconds: error.retryAfterSeconds ?? 60 });
      } else if (error instanceof PasskeyError && error.kind === 'network') {
        setState({ kind: 'network' });
      } else {
        setState({ kind: 'failed' });
      }
    }
  };

  const otherWay = `/auth/login?step_up=1&method=other&return=${encodeURIComponent(ret ?? '/')}`;
  const failed = state.kind !== 'idle' && state.kind !== 'waiting';
  return (
    <AuthPage>
      <AuthCard>
        <AuthText title="Confirm it is you">
          Use your passkey to continue. This keeps sensitive actions, such as creating an access
          token, behind a fresh sign-in.
        </AuthText>
        {state.kind === 'failed' ? (
          <AuthError>That passkey did not work. Try again or use another way.</AuthError>
        ) : null}
        {state.kind === 'throttled' ? (
          <AuthNote tone="warn" role="alert">
            Too many attempts. Try again in {waitText(state.seconds)}.
          </AuthNote>
        ) : null}
        {state.kind === 'network' ? (
          <AuthError>The server could not be reached. Check your connection.</AuthError>
        ) : null}
        {state.kind === 'waiting' ? (
          <div role="status" className="flex flex-col gap-1.5 text-fg-2">
            Waiting for your device...
            <div className="h-1 overflow-hidden rounded-full bg-line">
              <i className="block h-full w-2/5 animate-pulse rounded-[inherit] bg-accent motion-reduce:animate-none" />
            </div>
          </div>
        ) : null}
        <AuthButton
          disabled={state.kind === 'waiting'}
          onClick={() => {
            void confirm();
          }}
        >
          <Icon icon={Key} size={14} />
          {failed ? 'Try again' : 'Use a passkey'}
        </AuthButton>
        <AuthFine>
          <AuthLink href={otherWay}>Use another way</AuthLink>
        </AuthFine>
      </AuthCard>
    </AuthPage>
  );
}
