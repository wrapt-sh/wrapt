/**
 * The paths boot serves before sign-in. A leaf with no React and no page imports: boot reads it
 * while the pages themselves load on demand, so a signed-in person never downloads them.
 */

/** The step-up page: signed in, but a card without the shell (OS6h). */
export const CONFIRM_PATH = '/login/confirm';

/** The one public path that still asks for a session first: a signed-in administrator gets setup's signed-in screens. */
export const SETUP_PATH = '/setup';

/**
 * The page the desktop app loads, hidden, to finish the setup of a new Wrapt on this Mac (OV3b
 * D2). It starts with no session; outside the app it is Not found.
 */
export const LOCAL_SETUP_PATH = '/setup/local';

export const PUBLIC_PATHS: ReadonlySet<string> = new Set([
  '/login',
  '/login/refused',
  '/login/magic',
  '/signup',
  '/signup/confirm',
  '/reset',
  '/invite',
  SETUP_PATH,
  LOCAL_SETUP_PATH,
]);

/**
 * The paths served before sign-in, without a session and without the router (ADR-0109,
 * ADR-0120). `/setup` is public only for a visitor without a session: boot asks for the
 * bootstrap first and renders the router for a signed-in administrator (setup, resumed).
 */
export function isPublicPath(pathname: string): boolean {
  return PUBLIC_PATHS.has(pathname);
}
