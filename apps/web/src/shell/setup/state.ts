import type { Bootstrap } from '@wrapt/api-client/platform';

/** The route of setup (ADR-0120). */
export const SETUP_PATH = '/setup';

/** `/setup` with or without a trailing slash. */
export function isSetupPath(pathname: string): boolean {
  return pathname === SETUP_PATH || pathname === `${SETUP_PATH}/`;
}

/**
 * Whether an admin is held on setup: set from `bootstrap.setup_pending`, cleared when
 * setup is completed. The router guard reads it on every navigation.
 */
export interface SetupGate {
  isPending: () => boolean;
  /** Setup is complete: not pending any more. */
  complete: () => void;
}

/** `bootstrap.setup_pending`: only an admin while setup is pending ever gets `true`. */
export function setupPendingOf(bootstrap: Bootstrap): boolean {
  return bootstrap.setup_pending === true;
}

export function createSetupGate(pending: boolean): SetupGate {
  let held = pending;
  return {
    isPending: () => held,
    complete: () => {
      held = false;
    },
  };
}
