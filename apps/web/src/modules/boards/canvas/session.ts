import { ToolController, type Rng } from '@wrapt/board-engine';
import type { CollabClient, WraptYProvider } from '@wrapt/editor/provider';
import { Awareness } from 'y-protocols/awareness';
import * as Y from 'yjs';
import { BoardEditStore } from './edit-store';
import type { OfflineBoard } from './offline-session';

/** The person editing, as awareness shows them to the others. */
export interface BoardSessionUser {
  id: string;
  name: string;
}

export interface BoardSessionOptions {
  /** The board's UUID: what the socket joins. */
  docRef: string;
  user: BoardSessionUser;
  client: CollabClient;
  /** Clock for `ts` and `up` (default `Date.now`). */
  now?: () => number;
  /** Item id randomness (a seeded PRNG in tests). */
  rng?: Rng;
  /**
   * Called once when the leader refused this person's unsaved changes twice in a row with
   * `closed{resync}` (a change over an item, frame or text limit): the provider is already
   * stopped, so the refused state is never sent again, and the owner of the session replaces it
   * with a new one that shows what the server holds.
   */
  onRefused?: () => void;
  /**
   * The board's stored document (BD7b decision 4): applied to the document before the provider's
   * SyncStep1 answer, so the answer carries what the server lacks and the provider reports
   * `saved` only after the acknowledgement.
   */
  baseline?: Uint8Array | null;
  /**
   * Whether the person's cached role may write. A writable baseline is applied right after the
   * provider is created and before its first frame, so the provider counts it as unsent until
   * the server acknowledges it (the leave guard and "Saving…" cover it). With a read-only role the
   * stored document is not applied and the device forgets it: it may hold edits that were never
   * sent, which a viewer must not show as saved nor upload after a later promotion.
   */
  baselineWritable?: boolean;
  /** Appends the document's updates to the device; closed (and flushed) on `destroy`. */
  offline?: OfflineBoard | null;
}

/**
 * One open board: the Yjs document, awareness, the provider on the tab's boards socket, the
 * engine store (undo of this person's changes only, selection, viewport) and the tool controller.
 * The provider's changes carry its own origin, so the store's undo manager never sees them: undo
 * reverts what this person did and nothing that others (or the server) wrote.
 */
export interface BoardSession {
  readonly docRef: string;
  readonly doc: Y.Doc;
  readonly awareness: Awareness;
  readonly provider: WraptYProvider;
  readonly store: BoardEditStore;
  readonly controller: ToolController;
  /** True when a stored document was applied and the cached role may write: editing can start before the first sync. */
  readonly restored: boolean;
  /** The device store handle of this board; null for guests, without IndexedDB and in tests. */
  readonly offline: OfflineBoard | null;
  /** Leaves the room and releases everything. Safe to call twice. */
  destroy(): void;
}

/**
 * Opens a board. The document starts empty: `meta` and the items arrive with the server's sync
 * (the client never creates `meta`, so it cannot race the server's own).
 */
export function createBoardSession(options: BoardSessionOptions): BoardSession {
  const doc = new Y.Doc();
  const awareness = new Awareness(doc);
  awareness.setLocalStateField('user', { id: options.user.id, name: options.user.name });
  const baseline = options.baseline ?? null;
  const writable = options.baselineWritable === true;
  let restored = false;
  const restore = (): void => {
    if (baseline === null) return;
    try {
      Y.applyUpdate(doc, baseline, 'offline-baseline');
      restored = writable;
    } catch {
      // A corrupt stored document is ignored: the board opens from the server alone.
    }
  };
  if (!writable && baseline !== null) {
    // A read-only role cannot send what the stored document may hold unsent (an editor's offline
    // edits, then a downgrade), and a viewer's session must neither show it as saved nor upload
    // it after a later promotion: the device forgets it and the board opens from the server.
    options.offline?.forgetStored();
  }
  const provider = options.client.connector({ docRef: options.docRef, doc, awareness });
  // The connector sends nothing before this line returns (the join and the server's frames are
  // asynchronous), so this is still before the server's SyncStep1.
  if (writable) restore();
  options.offline?.attach(doc);
  const store = new BoardEditStore({
    doc,
    userId: `user:${options.user.id}`,
    now: options.now ?? Date.now,
    ...(options.rng ? { rng: options.rng } : {}),
  });
  const controller = new ToolController(store);
  let destroyed = false;
  /*
   * The leader ends a session with `closed{resync}` when it refuses a frame. The provider rejoins
   * by state vector, so a local document that still holds the refused state sends it again: the
   * first refusal gets that one retry (it may have been transient), the second in a row (no
   * acknowledgement in between) stops the provider before any further send.
   */
  let refusals = 0;
  provider.subscribeExtra((state) => {
    if (!state.unpersisted) refusals = 0;
  });
  provider.subscribeResync(({ unsent }) => {
    if (!unsent) {
      refusals = 0;
      return;
    }
    refusals += 1;
    if (refusals < 2 || destroyed) return;
    provider.destroy();
    options.onRefused?.();
  });
  return {
    docRef: options.docRef,
    doc,
    awareness,
    provider,
    store,
    controller,
    get restored() {
      return restored;
    },
    offline: options.offline ?? null,
    destroy() {
      if (destroyed) return;
      destroyed = true;
      provider.destroy();
      void options.offline?.close();
      store.dispose();
      awareness.destroy();
      doc.destroy();
    },
  };
}
