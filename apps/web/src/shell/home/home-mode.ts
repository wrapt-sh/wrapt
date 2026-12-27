import { HOME_MODE_KEY } from '../prefs';
import type { CurrentUser } from '../user';

/*
 * The mode Home's box was last in (plan E13): `localStorage['wrapt.home.mode']` holds
 * `{ user, mode }`. It is never written for a guest, a value of another user is dropped on read, and
 * sign-out clears it (`LOCAL_STORE_KEYS`). Storage is a convenience: a blocked one reads as nothing.
 */

type Viewer = Pick<CurrentUser, 'id' | 'role'>;

export function readHomeMode(user: Viewer): string | undefined {
  if (user.role === 'guest') return undefined;
  try {
    const raw = localStorage.getItem(HOME_MODE_KEY);
    if (raw === null) return undefined;
    const data = JSON.parse(raw) as { user?: unknown; mode?: unknown };
    if (data.user !== user.id) {
      localStorage.removeItem(HOME_MODE_KEY);
      return undefined;
    }
    return typeof data.mode === 'string' ? data.mode : undefined;
  } catch {
    return undefined;
  }
}

export function writeHomeMode(user: Viewer, mode: string): void {
  if (user.role === 'guest') return;
  try {
    localStorage.setItem(HOME_MODE_KEY, JSON.stringify({ user: user.id, mode }));
  } catch {
    // Losing the remembered mode must not break Home.
  }
}
