import { useEffect, useState } from 'react';
import type { LocationAdapter } from '@/boot/location';
import { AuthError, getOptions, type AuthOptions } from './auth-api';
import type { PlatformApi } from '@/data/api';

/** The token of `#token=<value>` (the form the reset, sign-up and setup links use), or `''`. */
export function tokenParam(hash: string): string {
  const match = /^#token=([^&]+)/.exec(hash);
  if (match?.[1] === undefined) return '';
  try {
    return decodeURIComponent(match[1]);
  } catch {
    return '';
  }
}

/**
 * Takes the fragment out of the address bar once the page has read its token, so it stays out of
 * history, a shared screenshot and any later `Referer`. `replaceUrl` defaults to
 * `history.replaceState`.
 */
export function useRemoveFragment(
  location: LocationAdapter,
  replaceUrl: ((url: string) => void) | undefined,
): void {
  useEffect(() => {
    if (location.hash === '') return;
    const clean = `${location.pathname}${location.search}`;
    if (replaceUrl) replaceUrl(clean);
    else window.history.replaceState(window.history.state, '', clean);
  }, [location, replaceUrl]);
}

/** What `useAuthOptionsState` reports once the options call has settled. */
export interface AuthOptionsState {
  /** The options, or `null` when they could not be read. */
  options: AuthOptions | null;
  /**
   * The onboarding gate refused the call (`403 onboarding_required`): the visitor has a session
   * whose onboarding is pending. It is the gate's own answer; nothing is read around it.
   */
  pending: boolean;
}

/**
 * The sign-in options for pages that need the instance name and a few flags, and whether the gate
 * refused the call because the person's onboarding is pending: `undefined` while loading.
 */
export function useAuthOptionsState(api: PlatformApi): AuthOptionsState | undefined {
  const [state, setState] = useState<AuthOptionsState>();
  useEffect(() => {
    const controller = new AbortController();
    void (async () => {
      try {
        const loaded = await getOptions(api, controller.signal);
        if (!controller.signal.aborted) setState({ options: loaded, pending: false });
      } catch (error) {
        const pending = error instanceof AuthError && error.kind === 'onboarding_required';
        if (!controller.signal.aborted) setState({ options: null, pending });
      }
    })();
    return () => {
      controller.abort();
    };
  }, [api]);
  return state;
}

/**
 * The sign-in options for pages that only need the instance name and a few flags: `undefined`
 * while loading, then the options, or `null` when they could not be read (the page then uses its
 * defaults rather than stopping).
 */
export function useAuthOptions(api: PlatformApi): AuthOptions | null | undefined {
  return useAuthOptionsState(api)?.options;
}
