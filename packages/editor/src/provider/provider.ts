import {
  applyAwarenessUpdate,
  encodeAwarenessUpdate,
  removeAwarenessStates,
} from 'y-protocols/awareness';
import * as Y from 'yjs';
import type {
  CollabConnection,
  CollabSession,
  CollabState,
  CollabStatus,
} from '../collab/types.ts';
import type { Backoff } from './backoff.ts';
import {
  decodeServerControl,
  decodeSyncMessage,
  encodeControl,
  encodeSyncMessage,
  type ReadOnlyReason,
  type Role,
  type ServerControl,
} from './frames.ts';
import type { Clock, NoteHandler, NoteLink } from './link.ts';

/** What the server lets this session do. `reason` is set by `read_only{reason}`. */
export type Access = { role: Role; readOnly: boolean; reason?: ReadOnlyReason };

/** `saved` and `saving` follow the acknowledgements; `offline` after 5 s without a session. */
export type SaveState = 'saved' | 'saving' | 'offline';

/** The provider's state beyond `CollabConnection`. */
export type ProviderState = {
  saveState: SaveState;
  unpersisted: boolean;
  rejected: boolean;
  access: Access | null;
  warning: string | null;
  closed: string | null;
};

/**
 * The `CollabConnection` of one note on the collaboration socket (ADR-0032), with the state the
 * Notes screen needs: whether the note is saved, why it is read-only, why it ended.
 */
export type WraptYProvider = CollabConnection &
  ProviderState & {
    /** Calls the listener when any of `ProviderState` changes; returns the unsubscribe function. */
    subscribeExtra(listener: (state: ProviderState) => void): () => void;
    /**
     * Calls the listener each time the server ends the session with `closed{resync}` (it refused a
     * frame). `unsent` is true when local content was still unsaved: that content is sent again
     * on the rejoin, so a content the server keeps refusing comes back, and the owner of the
     * document may decide to discard it. The provider is already rejoining (or backing off) when
     * the listener runs; destroying the provider from it is allowed.
     */
    subscribeResync(listener: (info: { unsent: boolean }) => void): () => void;
    /** The other participants' awareness states, including the server's synthetic agent entries. */
    awarenessStates(): ReadonlyMap<number, Record<string, unknown>>;
    /** Sends a change waiting in the 25 ms window at once. */
    flush(): void;
  };

export type ProviderOptions = {
  session: CollabSession;
  clock: Clock;
  /** The provider's own delays for `capacity` and repeated `resync` rejoins. */
  backoff: Backoff;
  /** Registers the provider's handler with the client and returns the link to it. */
  attach(handler: NoteHandler): NoteLink;
};

const BATCH_MS = 25;
const AWARENESS_MS = 150;
const OFFLINE_MS = 5000;
/** A join that lasted this long forgives earlier resyncs. */
const STABLE_MS = 10_000;

const TERMINAL = new Set(['not_found', 'removed', 'trashed', 'disabled']);

export function createProvider(options: ProviderOptions): WraptYProvider {
  const { doc, awareness } = options.session;
  const { clock, backoff } = options;
  /** The origin of everything the provider applies; its own changes are never sent back. */
  const origin = Symbol('wrapt-y-provider');

  let link: NoteLink | null = null;
  let destroyed = false;
  let closed: string | null = null;
  let frozenSave: SaveState = 'saved';

  let socketOpen = false;
  let phase: 'idle' | 'joining' | 'joined' = 'idle';
  let everJoined = false;
  let synced = false;
  let access: Access | null = null;
  let warning: string | null = null;

  // Persistence.
  let dirty = false;
  let rejected = false;
  let frames = 0;
  let acked = 0;
  let coverFrame: number | null = null;
  let answered = false;
  let batch: Uint8Array[] = [];
  let batchTimer: unknown = null;

  let offline = false;
  let offlineTimer: unknown = null;
  let rejoinTimer: unknown = null;
  let stableTimer: unknown = null;
  let resyncSpent = false;

  let awarenessTimer: unknown = null;
  let awarenessPending = false;
  let lastAwarenessAt = Number.NEGATIVE_INFINITY;

  const stateListeners = new Set<(state: CollabState) => void>();
  const extraListeners = new Set<(state: ProviderState) => void>();
  const resyncListeners = new Set<(info: { unsent: boolean }) => void>();
  let lastState = '';
  let lastExtra = '';

  const isDestroyed = (): boolean => destroyed;
  const writable = (): boolean => access !== null && !access.readOnly;
  const canSend = (): boolean =>
    link !== null && socketOpen && phase === 'joined' && !destroyed && closed === null;
  const canSendUpdates = (): boolean => canSend() && writable() && answered;

  const computeStatus = (): CollabStatus => {
    if (closed !== null) return 'offline';
    if (phase === 'joined' && socketOpen) return 'connected';
    if (!everJoined) return 'connecting';
    return socketOpen ? 'connecting' : 'offline';
  };

  const computeSave = (): SaveState => {
    if (closed !== null) return frozenSave;
    if (offline) return 'offline';
    if (phase === 'joined' && access?.readOnly === true) return 'saved';
    return dirty ? 'saving' : 'saved';
  };

  const snapshot = (): ProviderState => ({
    saveState: computeSave(),
    unpersisted: dirty,
    rejected,
    access: access === null ? null : { ...access },
    warning,
    closed,
  });

  const emit = (): void => {
    if (destroyed) return;
    const state: CollabState = { status: computeStatus(), synced };
    const stateKey = `${state.status}|${String(state.synced)}`;
    if (stateKey !== lastState) {
      lastState = stateKey;
      for (const listener of [...stateListeners]) listener({ ...state });
    }
    if (isDestroyed()) return; // a state listener may have destroyed the provider
    const extra = snapshot();
    const extraKey = JSON.stringify(extra);
    if (extraKey !== lastExtra) {
      lastExtra = extraKey;
      for (const listener of [...extraListeners]) listener(extra);
    }
  };

  const clearTimer = (handle: unknown): null => {
    if (handle !== null) clock.clearTimeout(handle);
    return null;
  };

  // --- sending -------------------------------------------------------------------------------

  const sendControl = (message: { t: 'join' } | { t: 'leave' }): void => {
    link?.send('control', encodeControl(message));
  };

  const sendFrame = (payload: Uint8Array, type: 'step2' | 'update'): void => {
    frames += 1;
    link?.send('sync', encodeSyncMessage({ type, data: payload }));
    if (type === 'update' || dirty) coverFrame = frames;
  };

  const flush = (): void => {
    batchTimer = clearTimer(batchTimer);
    if (batch.length === 0) return;
    const merged = batch.length === 1 ? (batch[0] as Uint8Array) : Y.mergeUpdates(batch);
    batch = [];
    if (!canSendUpdates()) return;
    sendFrame(merged, 'update');
    emit();
  };

  const dropBatch = (): void => {
    batch = [];
    batchTimer = clearTimer(batchTimer);
  };

  // --- awareness -----------------------------------------------------------------------------

  const removeRemoteAwareness = (): void => {
    const remote = [...awareness.getStates().keys()].filter((id) => id !== doc.clientID);
    if (remote.length > 0) removeAwarenessStates(awareness, remote, origin);
  };

  const sendAwareness = (): void => {
    if (!awarenessPending || !canSend()) return;
    awarenessPending = false;
    lastAwarenessAt = clock.now();
    link?.send('awareness', encodeAwarenessUpdate(awareness, [doc.clientID]));
  };

  const scheduleAwareness = (): void => {
    if (!canSend() || awarenessTimer !== null) return;
    const wait = Math.max(0, lastAwarenessAt + AWARENESS_MS - clock.now());
    if (wait === 0) {
      sendAwareness();
      return;
    }
    awarenessTimer = clock.setTimeout(() => {
      awarenessTimer = null;
      sendAwareness();
    }, wait);
  };

  const onAwarenessUpdate = (
    changes: { added: number[]; updated: number[]; removed: number[] },
    from: unknown,
  ): void => {
    if (from === origin || destroyed || closed !== null) return;
    const mine = [...changes.added, ...changes.updated, ...changes.removed].includes(doc.clientID);
    if (!mine) return;
    awarenessPending = true;
    scheduleAwareness();
  };

  // --- timers --------------------------------------------------------------------------------

  const startOfflineTimer = (): void => {
    if (offlineTimer !== null || offline || closed !== null) return;
    offlineTimer = clock.setTimeout(() => {
      offlineTimer = null;
      offline = true;
      emit();
    }, OFFLINE_MS);
  };

  /** The session is over (socket lost, or the server ended the note): keep local state, wait. */
  const sessionEnded = (): void => {
    phase = 'idle';
    answered = false;
    coverFrame = null;
    dropBatch();
    awarenessTimer = clearTimer(awarenessTimer);
    stableTimer = clearTimer(stableTimer);
    removeRemoteAwareness();
    startOfflineTimer();
  };

  const startJoin = (): void => {
    if (!socketOpen || destroyed || closed !== null) return;
    rejoinTimer = clearTimer(rejoinTimer);
    phase = 'joining';
    frames = 0;
    acked = 0;
    answered = false;
    coverFrame = null;
    sendControl({ t: 'join' });
    emit();
  };

  const scheduleRejoin = (ms: number): void => {
    rejoinTimer = clearTimer(rejoinTimer);
    rejoinTimer = clock.setTimeout(() => {
      rejoinTimer = null;
      if (socketOpen && phase === 'idle') startJoin();
    }, ms);
  };

  const terminate = (reason: string): void => {
    if (closed !== null) return;
    frozenSave = computeSave();
    closed = reason;
    phase = 'idle';
    dropBatch();
    for (const handle of [offlineTimer, rejoinTimer, stableTimer, awarenessTimer]) {
      clearTimer(handle);
    }
    offlineTimer = rejoinTimer = stableTimer = awarenessTimer = null;
    removeRemoteAwareness();
    link?.release();
    emit();
  };

  // --- server messages -----------------------------------------------------------------------

  /** Local content the server will never keep: remember that, forget the rest. */
  const dropForReadOnly = (): void => {
    if (dirty) rejected = true;
    dirty = false;
    coverFrame = null;
    dropBatch();
  };

  const onJoined = (message: Extract<ServerControl, { t: 'joined' }>): void => {
    if (phase === 'joined' && access !== null) {
      if (access.readOnly && !message.read_only) {
        // Promotion: the read-only session left the server's SyncStep1 unanswered, so join afresh.
        sendControl({ t: 'leave' });
        startJoin();
        return;
      }
      // The leader says why (`read_only{reason}`) when a session turns read-only, not again when a
      // later re-evaluation `joined` finds it read-only still: the reason stays until it is writable.
      const reason = message.read_only ? access.reason : undefined;
      access = {
        role: message.role,
        readOnly: message.read_only,
        ...(reason === undefined ? {} : { reason }),
      };
      if (message.read_only) dropForReadOnly();
      emit();
      return;
    }
    if (phase !== 'joining') return;
    phase = 'joined';
    everJoined = true;
    offline = false;
    offlineTimer = clearTimer(offlineTimer);
    access = { role: message.role, readOnly: message.read_only };
    link?.joined();
    stableTimer = clearTimer(stableTimer);
    stableTimer = clock.setTimeout(() => {
      stableTimer = null;
      resyncSpent = false;
      backoff.reset();
    }, STABLE_MS);
    if (message.read_only) dropForReadOnly();
    link?.send('sync', encodeSyncMessage({ type: 'step1', data: Y.encodeStateVector(doc) }));
    if (awareness.getLocalState() !== null) {
      awarenessPending = true;
      sendAwareness();
    }
    emit();
  };

  const onPersisted = (upto: number): void => {
    if (phase !== 'joined') return;
    acked = Math.max(acked, upto);
    if (coverFrame !== null && acked >= coverFrame && batch.length === 0) {
      dirty = false;
      coverFrame = null;
    }
    emit();
  };

  const onClosed = (reason: string): void => {
    if (TERMINAL.has(reason)) {
      terminate(reason);
      return;
    }
    const unsent = dirty;
    sessionEnded();
    if (reason === 'resync' && !resyncSpent) {
      resyncSpent = true;
      startJoin();
    } else {
      scheduleRejoin(backoff.next());
    }
    emit();
    if (reason === 'resync') {
      for (const listener of [...resyncListeners]) {
        if (destroyed) return;
        listener({ unsent });
      }
    }
  };

  const onControl = (message: ServerControl): void => {
    switch (message.t) {
      case 'joined':
        onJoined(message);
        return;
      case 'persisted':
        onPersisted(message.upto);
        return;
      case 'read_only':
        if (phase !== 'joined') return;
        access = { role: access?.role ?? 'viewer', readOnly: true, reason: message.reason };
        dropForReadOnly();
        emit();
        return;
      case 'warning':
        warning = message.reason;
        emit();
        return;
      case 'closed':
        onClosed(message.reason);
        return;
      case 'error':
        return;
    }
  };

  const onSync = (payload: Uint8Array): void => {
    if (phase !== 'joined') return;
    let message;
    try {
      message = decodeSyncMessage(payload);
    } catch {
      return;
    }
    if (message.type === 'step1') {
      if (!writable()) return;
      let diff: Uint8Array;
      try {
        diff = Y.encodeStateAsUpdate(doc, message.data);
      } catch {
        return;
      }
      sendFrame(diff, 'step2');
      answered = true;
      emit();
      return;
    }
    try {
      Y.applyUpdate(doc, message.data, origin);
    } catch {
      return;
    }
    if (message.type === 'step2' && !synced) {
      synced = true;
      emit();
    }
  };

  const handler: NoteHandler = {
    socketOpened() {
      if (destroyed || closed !== null) return;
      socketOpen = true;
      startJoin();
    },
    socketClosed() {
      if (destroyed || closed !== null) return;
      socketOpen = false;
      sessionEnded();
      emit();
    },
    terminal(reason) {
      if (destroyed) return;
      terminate(reason);
    },
    frame(kind, payload) {
      if (destroyed || closed !== null) return;
      if (kind === 'sync') onSync(payload);
      else if (kind === 'awareness') {
        if (phase !== 'joined') return;
        try {
          applyAwarenessUpdate(awareness, payload, origin);
        } catch {
          // A malformed awareness update is ignored.
        }
      } else {
        let message;
        try {
          message = decodeServerControl(payload);
        } catch {
          return;
        }
        onControl(message);
      }
    },
  };

  // --- the document ----------------------------------------------------------------------------

  const onDocUpdate = (update: Uint8Array, from: unknown): void => {
    if (from === origin || destroyed || closed !== null) return;
    if (phase === 'joined' && access?.readOnly === true) return; // never sent, nothing to persist
    dirty = true;
    if (canSendUpdates()) {
      batch.push(update);
      batchTimer ??= clock.setTimeout(flush, BATCH_MS);
    }
    emit();
  };

  doc.on('update', onDocUpdate);
  awareness.on('update', onAwarenessUpdate);
  startOfflineTimer();

  const provider: WraptYProvider = {
    get status() {
      return computeStatus();
    },
    get synced() {
      return synced;
    },
    get saveState() {
      return computeSave();
    },
    get unpersisted() {
      return dirty;
    },
    get rejected() {
      return rejected;
    },
    get access() {
      return access === null ? null : { ...access };
    },
    get warning() {
      return warning;
    },
    get closed() {
      return closed;
    },
    subscribe(listener) {
      if (destroyed) return () => undefined;
      stateListeners.add(listener);
      return () => {
        stateListeners.delete(listener);
      };
    },
    subscribeExtra(listener) {
      if (destroyed) return () => undefined;
      extraListeners.add(listener);
      return () => {
        extraListeners.delete(listener);
      };
    },
    subscribeResync(listener) {
      if (destroyed) return () => undefined;
      resyncListeners.add(listener);
      return () => {
        resyncListeners.delete(listener);
      };
    },
    awarenessStates() {
      const states = new Map<number, Record<string, unknown>>();
      for (const [id, state] of awareness.getStates()) {
        if (id !== doc.clientID) states.set(id, state);
      }
      return states;
    },
    flush,
    destroy() {
      if (destroyed) return;
      if (canSendUpdates() && batch.length > 0) flush();
      if (canSend()) {
        removeAwarenessStates(awareness, [doc.clientID], origin);
        link?.send('awareness', encodeAwarenessUpdate(awareness, [doc.clientID]));
      }
      if (socketOpen && phase !== 'idle') sendControl({ t: 'leave' });
      destroyed = true;
      doc.off('update', onDocUpdate);
      awareness.off('update', onAwarenessUpdate);
      for (const handle of [batchTimer, offlineTimer, rejoinTimer, stableTimer, awarenessTimer]) {
        clearTimer(handle);
      }
      stateListeners.clear();
      extraListeners.clear();
      resyncListeners.clear();
      link?.release();
    },
  };

  link = options.attach(handler);
  link.start();
  return provider;
}
