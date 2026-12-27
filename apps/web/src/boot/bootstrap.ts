import type { Bootstrap } from '@wrapt/api-client/platform';
import { ApiError } from '@wrapt/api-client/query';
import type { PlatformApi } from '@/data/api';
import type { LocationAdapter } from './location';

export type BootstrapResult =
  | { kind: 'ok'; bootstrap: Bootstrap }
  | { kind: 'unauthenticated' }
  | { kind: 'failed'; error: ApiError };

/** `GET /api/v1/bootstrap`: 200, 401 (sign in), or anything else (the boot error screen). */
export async function loadBootstrap(api: PlatformApi): Promise<BootstrapResult> {
  try {
    return { kind: 'ok', bootstrap: await api.getBootstrap() };
  } catch (error) {
    if (error instanceof ApiError && error.kind === 'unauthenticated') {
      return { kind: 'unauthenticated' };
    }
    return {
      kind: 'failed',
      error:
        error instanceof ApiError
          ? error
          : new ApiError({ kind: 'network', status: 0, cause: error }),
    };
  }
}

/** Whether a path belongs to the server's `/auth/*` pages (never redirect from there). */
export function isAuthPath(pathname: string): boolean {
  return pathname === '/auth' || pathname.startsWith('/auth/');
}

/**
 * Sends the browser to `/auth/login?return=<path, search and hash>` (plan D5). Returns false and
 * does nothing on a path under `/auth/`, so a failing sign-in page cannot loop.
 */
export function redirectToLogin(location: LocationAdapter): boolean {
  if (isAuthPath(location.pathname)) return false;
  const returnTo = `${location.pathname}${location.search}${location.hash}`;
  location.replace(`/auth/login?return=${encodeURIComponent(returnTo)}`);
  return true;
}

function sameSet(a: readonly string[], b: readonly string[]): boolean {
  if (a.length !== b.length) return false;
  const left = [...a].sort();
  const right = [...b].sort();
  return left.every((value, i) => value === right[i]);
}

/** The project list as the store holds it: ids, slugs and which modules are switched on. */
function projectsKey(bootstrap: Bootstrap): string {
  const projects = (bootstrap as Partial<Bootstrap>).projects ?? [];
  return JSON.stringify(
    projects
      .map((p) => [
        p.id,
        p.slug,
        p.modules
          .filter((m) => m.enabled)
          .map((m) => m.id)
          .sort(),
      ])
      .sort((x, y) => String(x[0]).localeCompare(String(y[0]))),
  );
}

/**
 * Whether two bootstraps give the user the same access: role, data classes, features, modules,
 * project isolation and the project list.
 */
export function sameAccess(a: Bootstrap, b: Bootstrap): boolean {
  return (
    a.role === b.role &&
    a.user.id === b.user.id &&
    sameSet(a.data_classes, b.data_classes) &&
    sameSet(a.features, b.features) &&
    sameSet(a.modules, b.modules) &&
    a.isolation === b.isolation &&
    projectsKey(a) === projectsKey(b)
  );
}

/**
 * Fetches bootstrap again (after `identity.grant.changed` or a reconnection, plan D14) and
 * compares it with the one the page booted with. The realtime wiring reloads the page on
 * `changed` and redirects to sign-in on `unauthenticated`. A failed refetch counts as `same`: the
 * next trigger tries again.
 */
export async function refetchBootstrap(
  api: PlatformApi,
  current: Bootstrap,
): Promise<'same' | 'changed' | 'unauthenticated'> {
  const result = await loadBootstrap(api);
  if (result.kind === 'unauthenticated') return 'unauthenticated';
  if (result.kind === 'failed') return 'same';
  return sameAccess(current, result.bootstrap) ? 'same' : 'changed';
}
