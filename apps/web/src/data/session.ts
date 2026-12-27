import { createStore, useStore, type StoreApi } from 'zustand';
import type { Role } from '@wrapt/api-client/platform';
import {
  COMMENT_DRAFTS_KEY,
  HOME_DISMISSED_KEY,
  HOME_MODE_KEY,
  RECENT_KEY,
  SINGLE_KEY_KEY,
} from '@/shell/prefs';

/** What the client knows about the signed-in session (filled from bootstrap at boot). */
export interface SessionState {
  /** The session's CSRF synchronizer token; `X-CSRF-Token` on every unsafe request. */
  csrfToken: string | undefined;
  userId: string | undefined;
  role: Role | undefined;
  setSession: (session: { csrfToken: string; userId: string; role: Role }) => void;
  reset: () => void;
}

export type SessionStore = StoreApi<SessionState>;

export function createSessionStore(): SessionStore {
  return createStore<SessionState>()((set) => ({
    csrfToken: undefined,
    userId: undefined,
    role: undefined,
    setSession: ({ csrfToken, userId, role }) => {
      set({ csrfToken, userId, role });
    },
    reset: () => {
      set({ csrfToken: undefined, userId: undefined, role: undefined });
    },
  }));
}

/** The app's session store. */
export const sessionStore: SessionStore = createSessionStore();

export function useSession<T>(selector: (state: SessionState) => T): T {
  return useStore(sessionStore, selector);
}

type ClearHook = () => void | Promise<void>;
const clearHooks = new Set<ClearHook>();

/**
 * Registers something that must be emptied on sign-out, a 401 or a user change (the persisted
 * query cache registers its `clearAll` here). Returns the unregister function.
 */
export function registerClearHook(hook: ClearHook): () => void {
  clearHooks.add(hook);
  return () => {
    clearHooks.delete(hook);
  };
}

/** Which Notes tree rows are open; read and written by `modules/notes/tree-memory.ts`. */
export const NOTES_TREE_KEY = 'wrapt.notes.tree';

/** Browser-side keys of the shell's local stores that must not outlive the session (README "Client-side stores"). */
export const LOCAL_STORE_KEYS: readonly string[] = [
  RECENT_KEY,
  SINGLE_KEY_KEY,
  COMMENT_DRAFTS_KEY,
  HOME_MODE_KEY,
  HOME_DISMISSED_KEY,
  // Here and not in a clear hook of the module: its code may not have loaded when she signs out.
  NOTES_TREE_KEY,
];

/** `sessionStorage` key prefix of the mail compose drafts kept across the Google redirect (MAIL-FR-03). */
export const MAIL_DRAFT_PREFIX = 'wrapt.mail.draft:';

function clearMailDrafts(): void {
  try {
    const keys: string[] = [];
    for (let i = 0; i < sessionStorage.length; i += 1) {
      const key = sessionStorage.key(i);
      if (key?.startsWith(MAIL_DRAFT_PREFIX)) keys.push(key);
    }
    for (const key of keys) sessionStorage.removeItem(key);
  } catch {
    // A blocked storage has nothing to clear.
  }
}

export interface ClearOptions {
  store?: SessionStore;
  /** Defaults to `localStorage`. */
  storage?: Pick<Storage, 'removeItem'> | null;
}

/**
 * Drops everything the client holds for this user: the session store, the shell's local stores
 * (recent refs, the single-key shortcut switch, comment drafts, Home's mode, the open Notes rows) and whatever the registered hooks clear
 * (persisted cache). The theme preference is a browser display setting and stays. Hooks run
 * even when one fails; their promises are awaited together.
 */
export async function clearClientState({
  store = sessionStore,
  storage,
}: ClearOptions = {}): Promise<void> {
  store.getState().reset();
  let target: Pick<Storage, 'removeItem'> | null | undefined = storage;
  if (target === undefined) {
    try {
      target = globalThis.localStorage;
    } catch {
      target = null;
    }
  }
  for (const key of LOCAL_STORE_KEYS) {
    try {
      target?.removeItem(key);
    } catch {
      // A blocked storage has nothing to clear.
    }
  }
  clearMailDrafts();
  await Promise.allSettled(
    [...clearHooks].map(async (hook) => {
      await hook();
    }),
  );
}
