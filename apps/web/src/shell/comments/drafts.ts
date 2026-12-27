import { registerClearHook, sessionStore } from '@/data/session';
import { COMMENT_DRAFTS_KEY } from '@/shell/prefs';
import type { CurrentUser } from '@/shell/user';

type DraftStorage = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;
let sessionEpoch = 0;
const pendingSaves = new Set<() => void>();
registerClearHook(() => {
  sessionEpoch++;
  for (const cancel of [...pendingSaves]) cancel();
});

/** Storage is optional and untrusted. Guests neither read nor write another viewer's drafts. */
export function createCommentDrafts(
  user: Pick<CurrentUser, 'id' | 'role'>,
  storage?: DraftStorage | null,
) {
  const epoch = sessionEpoch;
  const canStore = () =>
    epoch === sessionEpoch && user.role !== 'guest' && sessionStore.getState().userId === user.id;
  const timers = new Map<string, () => void>();
  const cancel = (key: string) => timers.get(key)?.();
  const getStore = () => (storage === undefined ? globalThis.localStorage : storage);
  const readAll = (): Record<string, string> => {
    if (!canStore()) return {};
    try {
      const raw = getStore()?.getItem(COMMENT_DRAFTS_KEY);
      if (!raw) return {};
      const value = JSON.parse(raw) as { user?: unknown; drafts?: unknown } | null;
      if (
        value?.user !== user.id ||
        typeof value.drafts !== 'object' ||
        value.drafts === null ||
        Array.isArray(value.drafts)
      )
        return {};
      return Object.fromEntries(
        Object.entries(value.drafts).filter(
          (entry): entry is [string, string] => typeof entry[1] === 'string',
        ),
      );
    } catch {
      return {};
    }
  };
  const writeAll = (drafts: Record<string, string>) => {
    if (!canStore()) return;
    try {
      if (Object.keys(drafts).length)
        getStore()?.setItem(COMMENT_DRAFTS_KEY, JSON.stringify({ user: user.id, drafts }));
      else getStore()?.removeItem(COMMENT_DRAFTS_KEY);
    } catch {
      /* Storage is a convenience; the composer still works when it is blocked. */
    }
  };
  const write = (key: string, value: string) => {
    cancel(key);
    const drafts = readAll();
    if (value) {
      drafts[key] = value;
      writeAll(drafts);
    } else writeAll(Object.fromEntries(Object.entries(drafts).filter(([entry]) => entry !== key)));
  };
  return {
    read: (key: string) => readAll()[key] ?? '',
    write,
    schedule: (key: string, value: string) => {
      cancel(key);
      if (!canStore()) return;
      const timer = setTimeout(() => {
        cancelSave();
        write(key, value);
      }, 300);
      const cancelSave = () => {
        clearTimeout(timer);
        timers.delete(key);
        pendingSaves.delete(cancelSave);
      };
      timers.set(key, cancelSave);
      pendingSaves.add(cancelSave);
    },
    cancel,
    remove: (key: string) => {
      cancel(key);
      writeAll(Object.fromEntries(Object.entries(readAll()).filter(([entry]) => entry !== key)));
    },
  };
}
