import type { Bootstrap } from '@wrapt/api-client/platform';
import type { OnboardingState } from './types';

/**
 * Whether the person is held on the first-run checklist (ADR-0109): set from
 * `bootstrap.onboarding.state === 'pending'`, cleared by a successful `:complete`. The router
 * guard reads it on every navigation; the checklist clears it and reloads the page.
 */
export interface OnboardingGate {
  isPending: () => boolean;
  /** The person finished onboarding: not pending any more. */
  complete: () => void;
  subscribe: (listener: () => void) => () => void;
}

/** `bootstrap.onboarding.state`, absent from a server that predates ADR-0109. */
export function onboardingStateOf(bootstrap: Bootstrap): OnboardingState | undefined {
  return (bootstrap as Partial<Bootstrap>).onboarding?.state;
}

/** Guests and the states `not_required` and `done` (and an absent state) are never pending. */
export function createOnboardingGate(state: OnboardingState | undefined): OnboardingGate {
  let pending = state === 'pending';
  const listeners = new Set<() => void>();
  return {
    isPending: () => pending,
    complete: () => {
      if (!pending) return;
      pending = false;
      for (const listener of [...listeners]) listener();
    },
    subscribe: (listener) => {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
  };
}

/** The full-screen checklist route. */
export const WELCOME_PATH = '/welcome';

/** `/welcome` with or without a trailing slash. */
export function isWelcomePath(pathname: string): boolean {
  return pathname === WELCOME_PATH || pathname === `${WELCOME_PATH}/`;
}
