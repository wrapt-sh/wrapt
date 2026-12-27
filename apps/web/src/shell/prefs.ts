import { ApiError } from '@wrapt/api-client/query';
import type { CurrentUser } from './user';

/** The shell's client-side stores (apps/web/README.md lists them for sign-out clearing). */
export const SINGLE_KEY_KEY = 'wrapt.shortcuts.single-key';
/**
 * The palette's recents as this browser kept them before HL1 (home-launchpad E8). Never written
 * any more: `moveLocalRecents` posts what is left to the server once and deletes it.
 */
export const RECENT_KEY = 'wrapt.palette.recent';
export const COMMENT_DRAFTS_KEY = 'wrapt.comments.drafts';
/** Home's last box mode (plan E13): `{ user, mode }`; read and written by `shell/home/home-mode.ts`. */
export const HOME_MODE_KEY = 'wrapt.home.mode';
/** Home's hidden suggestion cards (plan E13): `{ user, items }`; read and written by `shell/home/dismissed.ts`. */
export const HOME_DISMISSED_KEY = 'wrapt.home.dismissed';

const MAX_RECENT = 10;

export interface LocalPrefs {
  /** WCAG 2.1.4 off-switch for single-key shortcuts; on by default. */
  singleKeyShortcuts: () => boolean;
  setSingleKeyShortcuts: (on: boolean) => void;
  /** The refs of the legacy recents key, newest first. Empty for a guest or another user's list. */
  recentRefs: () => string[];
  clearRecentRefs: () => void;
}

interface Options {
  user: Pick<CurrentUser, 'id' | 'role'>;
  /** Defaults to `localStorage`; `null` simulates an environment without storage. */
  storage?: Storage | null;
}

function defaultStorage(): Storage | null {
  try {
    return globalThis.localStorage;
  } catch {
    return null;
  }
}

/** Every storage access is wrapped: a blocked or throwing storage falls back to defaults. */
export function createLocalPrefs({ user, storage }: Options): LocalPrefs {
  const store = storage === undefined ? defaultStorage() : storage;

  const read = (key: string): string | null => {
    try {
      return store?.getItem(key) ?? null;
    } catch {
      return null;
    }
  };
  const write = (key: string, value: string | null): void => {
    try {
      if (value === null) store?.removeItem(key);
      else store?.setItem(key, value);
    } catch {
      // Storage is a convenience; losing a write must not break the shell.
    }
  };

  const recentRefs = (): string[] => {
    if (user.role === 'guest') return [];
    const raw = read(RECENT_KEY);
    if (raw === null) return [];
    try {
      const data = JSON.parse(raw) as { user?: unknown; refs?: unknown };
      if (data.user !== user.id) {
        // Another user's list: drop it, it must never be shown to this user.
        write(RECENT_KEY, null);
        return [];
      }
      return Array.isArray(data.refs)
        ? data.refs.filter((r): r is string => typeof r === 'string').slice(0, MAX_RECENT)
        : [];
    } catch {
      return [];
    }
  };

  return {
    singleKeyShortcuts: () => read(SINGLE_KEY_KEY) !== 'off',
    setSingleKeyShortcuts: (on) => {
      write(SINGLE_KEY_KEY, on ? null : 'off');
    },
    recentRefs,
    clearRecentRefs: () => {
      write(RECENT_KEY, null);
    },
  };
}

/**
 * Whether the server refused one ref for good (not visible to her, malformed), as opposed to not
 * being reachable or not answering, after which the move is tried again at the next load.
 */
function refused(error: unknown): boolean {
  return (
    error instanceof ApiError &&
    (error.kind === 'not_found' ||
      error.kind === 'validation' ||
      error.kind === 'forbidden' ||
      error.kind === 'conflict')
  );
}

/**
 * Moves the legacy recents key to the server, once (home-launchpad E8): posts its refs oldest
 * first, so the newest stays newest, skips any the server refuses, then deletes the key. When the
 * server cannot be reached the key stays and the next load tries again. A guest has nothing to
 * move, and another user's list is dropped unread.
 */
export async function moveLocalRecents(
  prefs: Pick<LocalPrefs, 'recentRefs' | 'clearRecentRefs'>,
  record: (ref: string) => Promise<void>,
): Promise<void> {
  const refs = prefs.recentRefs();
  for (const ref of [...refs].reverse()) {
    try {
      await record(ref);
    } catch (error) {
      if (!refused(error)) return;
    }
  }
  prefs.clearRecentRefs();
}
