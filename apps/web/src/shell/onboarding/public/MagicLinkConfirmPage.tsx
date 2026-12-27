import { useState } from 'react';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from '@/boot/location';
import { AuthButton, AuthCard, AuthError, AuthFine, AuthNote, AuthText } from './AuthCard';
import { AuthError as AuthFailure, confirmMagicLink } from './auth-api';
import { tokenParam, useAuthOptionsState, useRemoveFragment } from './fragment';

/** The sign-in page with the link form open (`LoginPage` reads `?link=1`). */
const NEW_LINK_PATH = '/login?link=1';

/**
 * Where a person whose onboarding is pending asks for a new link: the server step-up page, which
 * offers them the email-link step-up (`POST /auth/magic-link/step-up`) and returns to `/welcome`.
 * `/login?link=1` needs `GET /auth/options`, which the onboarding gate refuses them.
 */
const PENDING_NEW_LINK_PATH = `/auth/login?step_up=1&return=${encodeURIComponent('/welcome')}`;

type Failure = 'expired' | 'wrong_browser';

export interface MagicLinkConfirmPageProps {
  api: PlatformApi;
  location: LocationAdapter;
  /** Removes the token from the address bar. Defaults to `history.replaceState`. */
  replaceUrl?: (url: string) => void;
}

function waitText(seconds: number): string {
  if (seconds <= 60) return 'a minute';
  return `${String(Math.ceil(seconds / 60))} minutes`;
}

function problem(error: unknown): { text: string; warn: boolean } {
  if (error instanceof AuthFailure) {
    if (error.kind === 'throttled') {
      return {
        text: `Too many attempts. Try again in ${waitText(error.retryAfterSeconds ?? 60)}.`,
        warn: true,
      };
    }
    if (error.kind === 'network') {
      return { text: 'The server could not be reached. Check your connection.', warn: false };
    }
  }
  return { text: 'Something went wrong. Try again.', warn: false };
}

/**
 * `/login/magic`: the emailed link lands here (`/auth/magic-link/confirm#token=...` is sent on).
 * The token is read once and removed from the address bar. Opening the page signs nobody in and
 * posts nothing, so a mail scanner that renders it cannot use the link; the person presses one
 * button, which posts the token once (mockup `magic-confirm`, `magic-bad`, `magic-wrong`).
 */
export function MagicLinkConfirmPage({ api, location, replaceUrl }: MagicLinkConfirmPageProps) {
  const [token] = useState(() => tokenParam(location.hash));
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<Failure>();
  const [notice, setNotice] = useState<{ text: string; warn: boolean }>();
  const state = useAuthOptionsState(api);
  useRemoveFragment(location, replaceUrl);

  if (state === undefined) {
    return (
      <AuthCard>
        <p role="status" className="m-0 text-fg-2">
          Loading…
        </p>
      </AuthCard>
    );
  }
  const name = state.options?.instance_name ?? 'Wrapt';
  const newLinkPath = state.pending ? PENDING_NEW_LINK_PATH : NEW_LINK_PATH;

  const newLink = (label: string) => (
    <AuthButton
      onClick={() => {
        location.assign(newLinkPath);
      }}
    >
      {label}
    </AuthButton>
  );

  const finish = async () => {
    if (busy) return;
    setBusy(true);
    setNotice(undefined);
    try {
      const target = await confirmMagicLink(api, token);
      // Stay busy: the page is about to be left, and a second press must not post again.
      location.assign(target);
    } catch (error) {
      setBusy(false);
      if (error instanceof AuthFailure && error.kind === 'invalid_or_expired') {
        setFailure('expired');
      } else if (error instanceof AuthFailure && error.kind === 'wrong_browser') {
        setFailure('wrong_browser');
      } else {
        setNotice(problem(error));
      }
    }
  };

  if (token === '') {
    return (
      <AuthCard instanceName={name}>
        <AuthText title="This link is incomplete">
          The sign-in code is missing from the address. Some mail programs cut the end of a link.
          Ask for a new one.
        </AuthText>
        {newLink('Email me a new link')}
      </AuthCard>
    );
  }
  if (failure === 'expired') {
    return (
      <AuthCard instanceName={name}>
        <AuthText title="This link has expired or was already used">
          Sign-in links work once and for 15 minutes.
        </AuthText>
        {newLink('Email me a new link')}
      </AuthCard>
    );
  }
  if (failure === 'wrong_browser') {
    return (
      <AuthCard instanceName={name}>
        <AuthText title="Open the link in the browser where you asked for it">
          This link was requested in another browser or device. Nothing was used up: the link still
          works there. To sign in here, ask for a link from this browser.
        </AuthText>
        {newLink('Email me a link here')}
      </AuthCard>
    );
  }
  return (
    <AuthCard instanceName={name}>
      <AuthText title={`Finish signing in to ${name}`} />
      {notice === undefined ? null : notice.warn ? (
        <AuthNote tone="warn" role="alert">
          {notice.text}
        </AuthNote>
      ) : (
        <AuthError>{notice.text}</AuthError>
      )}
      <AuthButton
        disabled={busy}
        onClick={() => {
          void finish();
        }}
      >
        Sign in
      </AuthButton>
      <AuthFine>
        Opening this link did not sign you in yet. This protects the link from mail scanners.
      </AuthFine>
    </AuthCard>
  );
}
