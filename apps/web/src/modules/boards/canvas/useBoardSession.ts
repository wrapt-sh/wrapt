import type { CollabClient, WraptYProvider, ProviderState } from '@wrapt/editor/provider';
import { useCallback, useLayoutEffect, useMemo, useState, useSyncExternalStore } from 'react';
import { boardsCollab } from '../collab';
import {
  discardOfflineBoard,
  openOfflineBoard,
  type OfflineBoard,
  type OfflineOptions,
} from './offline-session';
import { createBoardSession, type BoardSession, type BoardSessionUser } from './session';

/** What the hook needs of the device store; absent means the board is not persisted at all. */
export interface BoardOfflineOptions extends Omit<OfflineOptions, 'userId'> {
  /** Whether the person's cached role on the board may write (see `BoardSessionOptions.baselineWritable`). */
  writable: boolean;
}

/*
 * The session is an external resource: it is opened when a component subscribes and closed when
 * the last one leaves (a `useSyncExternalStore` slot), so rendering has no side effect and React
 * StrictMode's mount, unmount, mount ends with exactly one open session.
 */

interface SlotConfig {
  client: () => CollabClient;
  now: (() => number) | undefined;
  onRefused: (() => void) | undefined;
  offline: BoardOfflineOptions | undefined;
}

interface Slot {
  /** Which opening of the board this is: a new one is a fresh session on the same board. */
  generation: number;
  attach: (listener: () => void) => () => void;
  read: () => BoardSession | null;
  /** Sets what the next opening uses; called from a layout effect, before the subscription. */
  configure: (config: SlotConfig) => void;
}

function makeSlot(docRef: string, user: BoardSessionUser, generation: number): Slot {
  let session: BoardSession | null = null;
  /** The opening that waits for the stored document, until it is built or cancelled. */
  let waiting: { cancelled: boolean; offline: OfflineBoard } | null = null;
  let config: SlotConfig = {
    client: boardsCollab,
    now: undefined,
    onRefused: undefined,
    offline: undefined,
  };
  const listeners = new Set<() => void>();

  const build = (offline: OfflineBoard | null, baseline: Uint8Array | null): void => {
    const { now } = config;
    session = createBoardSession({
      docRef,
      user,
      client: config.client(),
      ...(now ? { now } : {}),
      // Read when it fires, so the owner's callback may change between renders.
      onRefused: () => {
        config.onRefused?.();
      },
      baseline,
      baselineWritable: config.offline?.writable === true,
      offline,
    });
  };

  const open = (): void => {
    const { offline: settings } = config;
    const offline = settings ? openOfflineBoard(docRef, { ...settings, userId: user.id }) : null;
    if (offline === null) {
      build(null, null);
      return;
    }
    // The board opens when the stored document has been read (at most 1.5 s), so the provider's
    // join already finds it in the document.
    const token = { cancelled: false, offline };
    waiting = token;
    void offline.baseline.then((baseline) => {
      if (token.cancelled) return;
      waiting = null;
      build(offline, baseline);
      for (const listener of [...listeners]) listener();
    });
  };

  return {
    generation,
    read: () => session,
    configure(next) {
      config = next;
    },
    attach(listener) {
      listeners.add(listener);
      if (session === null && waiting === null) open();
      return () => {
        listeners.delete(listener);
        if (listeners.size > 0) return;
        if (waiting !== null) {
          waiting.cancelled = true;
          waiting.offline.abandon();
          waiting = null;
        }
        if (session !== null) {
          const done = session;
          session = null;
          done.destroy();
        }
      };
    },
  };
}

/**
 * The open board `docRef` for `user`, or null for the first render (before the subscription).
 * The session is tied to the board, the person and `epoch` only: a new `client`, `now` or
 * `onRefused` function on a later render does not reopen it.
 */
export function useBoardSession(
  docRef: string,
  user: BoardSessionUser,
  options: {
    client?: () => CollabClient;
    now?: () => number;
    epoch?: number;
    /** Persists the board on this device and restores it on opening; omit for no persistence. */
    offline?: BoardOfflineOptions;
    /** See `BoardSessionOptions.onRefused`; read when it fires, so it may change between renders. */
    onRefused?: () => void;
  } = {},
): BoardSession | null {
  const { id, name } = user;
  const client = options.client ?? boardsCollab;
  const now = options.now;
  const onRefused = options.onRefused;
  const epoch = options.epoch ?? 0;
  const offline = options.offline;
  const slot = useMemo(() => makeSlot(docRef, { id, name }, epoch), [docRef, id, name, epoch]);
  useLayoutEffect(() => {
    slot.configure({ client, now, onRefused, offline });
  }, [slot, client, now, onRefused, offline]);
  return useSyncExternalStore(slot.attach, slot.read, () => null);
}

const snapshots = new WeakMap<WraptYProvider, { key: string; value: ProviderState }>();

function readState(provider: WraptYProvider): ProviderState {
  const value: ProviderState = {
    saveState: provider.saveState,
    unpersisted: provider.unpersisted,
    rejected: provider.rejected,
    access: provider.access === null ? null : { ...provider.access },
    warning: provider.warning,
    closed: provider.closed,
  };
  const key = JSON.stringify(value);
  const cached = snapshots.get(provider);
  if (cached?.key === key) return cached.value;
  snapshots.set(provider, { key, value });
  return value;
}

/** The provider's save state, access, warning and close reason; null before a session exists. */
export function useProviderState(provider: WraptYProvider | null): ProviderState | null {
  const subscribe = useCallback(
    (listener: () => void) => (provider ? provider.subscribeExtra(listener) : () => undefined),
    [provider],
  );
  const getSnapshot = useCallback(() => (provider ? readState(provider) : null), [provider]);
  return useSyncExternalStore(subscribe, getSnapshot, () => null);
}

/** Whether the server's state has been applied to the document (it never returns to false). */
export function useProviderSynced(provider: WraptYProvider | null): boolean {
  const subscribe = useCallback(
    (listener: () => void) => (provider ? provider.subscribe(listener) : () => undefined),
    [provider],
  );
  const getSnapshot = useCallback(() => provider?.synced === true, [provider]);
  return useSyncExternalStore(subscribe, getSnapshot, () => false);
}

/**
 * `useBoardSession`, rebuilt from the server when the session was rejected: it became read-only
 * with local content the server will never keep (an editor downgraded before an update was sent).
 * That content must not stay on the canvas as if it were saved, nor be uploaded when the role
 * returns, so the old session is closed and a new one opens, which shows what the server holds.
 * `rejected` stays true afterwards, for the notice.
 *
 * It also rebuilds when the leader refuses the same unsaved change twice with `closed{resync}`
 * (a change that breaks an item, frame or text limit), so that change is not sent in a loop;
 * `tooLarge` stays true afterwards, for the notice.
 */
export function useRebuildingBoardSession(
  docRef: string,
  user: BoardSessionUser,
  options: {
    client?: () => CollabClient;
    now?: () => number;
    offline?: BoardOfflineOptions;
  } = {},
): { session: BoardSession | null; rejected: boolean; tooLarge: boolean } {
  const [epoch, setEpoch] = useState(0);
  const [rejected, setRejected] = useState(false);
  const [tooLarge, setTooLarge] = useState(false);
  const [rebuilt, setRebuilt] = useState<WraptYProvider | null>(null);
  // Before a rebuild, whatever the device holds for the board is deleted and its writers closed,
  // so the refused or rejected content cannot be loaded again by the replacement session.
  const forgetDevice = (): void => {
    const { offline } = options;
    if (offline && !offline.guest) void discardOfflineBoard(docRef, offline.store);
  };
  const session = useBoardSession(docRef, user, {
    ...options,
    epoch,
    onRefused: () => {
      // The leader refused the same unsaved change twice (it breaks a limit): open the board anew,
      // and first forget what the device holds, so the refused change cannot come back from it.
      forgetDevice();
      setTooLarge(true);
      setEpoch((current) => current + 1);
    },
  });
  const state = useProviderState(session?.provider ?? null);
  if (session !== null && state?.rejected === true && session.provider !== rebuilt) {
    setRebuilt(session.provider);
    forgetDevice();
    setRejected(true);
    setEpoch((current) => current + 1);
  }
  return { session, rejected, tooLarge };
}
