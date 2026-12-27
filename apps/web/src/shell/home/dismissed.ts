import { HOME_DISMISSED_KEY } from '../prefs';
import type { CurrentUser } from '../user';

/*
 * The suggestion cards the person hid (plan E9, E13; SHL-FR-143): a card's × hides it until the next
 * day. `localStorage['wrapt.home.dismissed']` holds `{ user, items: [{ id, until }] }`, where `id` is
 * `<module>:<suggestion id>` and `until` the local date (`YYYY-MM-DD`) on which the card may show
 * again. It is never written for a guest, a value of another user is dropped on read, expired items
 * are dropped on write, and sign-out clears it (`LOCAL_STORE_KEYS`). Storage is a convenience: a
 * blocked one reads as nothing.
 */

type Viewer = Pick<CurrentUser, 'id' | 'role'>;

export interface Dismissal {
  id: string;
  until: string;
}

function isDismissal(value: unknown): value is Dismissal {
  if (typeof value !== 'object' || value === null) return false;
  const { id, until } = value as { id?: unknown; until?: unknown };
  return typeof id === 'string' && typeof until === 'string';
}

/** The person's dismissals still in force on `today`. */
export function readDismissed(user: Viewer, today: string): readonly Dismissal[] {
  if (user.role === 'guest') return [];
  try {
    const raw = localStorage.getItem(HOME_DISMISSED_KEY);
    if (raw === null) return [];
    const data = JSON.parse(raw) as { user?: unknown; items?: unknown };
    if (data.user !== user.id) {
      localStorage.removeItem(HOME_DISMISSED_KEY);
      return [];
    }
    return Array.isArray(data.items)
      ? data.items.filter(isDismissal).filter((d) => d.until > today)
      : [];
  } catch {
    return [];
  }
}

/** Stores `items` for the person (nothing for a guest). */
export function writeDismissed(user: Viewer, items: readonly Dismissal[]): void {
  if (user.role === 'guest') return;
  try {
    localStorage.setItem(HOME_DISMISSED_KEY, JSON.stringify({ user: user.id, items }));
  } catch {
    // Losing a dismissal only brings the card back.
  }
}
