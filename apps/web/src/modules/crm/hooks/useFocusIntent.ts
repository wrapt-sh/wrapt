import { useEffect, useSyncExternalStore, type RefObject } from 'react';

/*
 * "Open the card and put the cursor where I meant" (PRD-10 section 6: `n` sets the next action, `c`
 * writes a comment). The board cannot reach into a drawer that is not mounted yet, so it leaves an
 * intent here; the control it names takes it when it appears (or at once if it is already there),
 * focuses itself and clears the intent. An intent nobody takes within a few seconds is dropped, so
 * it cannot surprise a later, unrelated open.
 */

export type FocusKind = 'next-action' | 'comment';

interface Intent {
  kind: FocusKind;
  at: number;
}

const TTL_MS = 5000;
let pending: Intent | undefined;
const listeners = new Set<() => void>();

/** Asks the next company drawer or page that shows `kind` to focus it. */
export function requestFocus(kind: FocusKind): void {
  pending = { kind, at: Date.now() };
  for (const listener of listeners) listener();
}

const subscribe = (listener: () => void): (() => void) => {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
};
const snapshot = (): Intent | undefined => pending;

/**
 * Focuses the first element under `scope` that matches `selector` when `kind` was asked for. The
 * element may arrive later (a lazy editor), so the scope is watched until it does.
 */
export function useFocusIntent(
  kind: FocusKind,
  scope: RefObject<HTMLElement | null>,
  selector: string,
): void {
  const intent = useSyncExternalStore(subscribe, snapshot, snapshot);
  useEffect(() => {
    const root = scope.current;
    if (!root || intent?.kind !== kind || pending !== intent) return;
    if (Date.now() - intent.at > TTL_MS) {
      pending = undefined;
      return;
    }
    const take = (): boolean => {
      const target = root.querySelector<HTMLElement>(selector);
      if (!target || pending !== intent) return false;
      pending = undefined;
      // After the peek's own initial focus of its title, which is queued a frame after it mounts.
      requestAnimationFrame(() => {
        target.focus();
      });
      return true;
    };
    if (take()) return;
    const observer = new MutationObserver(() => {
      if (take()) observer.disconnect();
    });
    observer.observe(root, { childList: true, subtree: true, attributes: true });
    const timer = setTimeout(() => {
      observer.disconnect();
    }, TTL_MS);
    return () => {
      observer.disconnect();
      clearTimeout(timer);
    };
  }, [intent, kind, scope, selector]);
}
