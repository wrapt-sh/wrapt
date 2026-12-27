import {
  applyAwarenessUpdate,
  encodeAwarenessUpdate,
  removeAwarenessStates,
  type Awareness,
} from 'y-protocols/awareness';
import * as Y from 'yjs';
import type {
  CollabConnection,
  CollabConnector,
  CollabSession,
  CollabState,
  CollabStatus,
} from '../collab/types.ts';

/** The origin of every update the network applies; the network never relays updates with it. */
const NETWORK = Symbol('memory-network');

export type MemoryNetworkOptions = {
  /**
   * `sync` (default): updates are applied to the other peers inside the call that made them.
   * `manual`: updates are queued per recipient until `flush()` or `deliver()`; a joining peer
   * also becomes synced only then.
   */
  delivery?: 'sync' | 'manual';
};

export type MemoryNetwork = {
  /** A `CollabConnector`: joins the room `docRef` with the given document and awareness. */
  readonly connect: CollabConnector;
  /** Delivers every queued message (manual delivery; a no-op otherwise). */
  flush(): void;
  /**
   * Delivers one queued message and returns whether there was one. `pick(count)` chooses its
   * index in the queue (default 0, the oldest), so a test can deliver in any order.
   */
  deliver(pick?: (count: number) => number): boolean;
  /** How many messages are queued. */
  readonly pending: number;
  /** `false`: the peer neither sends nor receives (status `offline`). `true`: it resyncs by state vector. */
  setOnline(doc: Y.Doc, online: boolean): void;
};

type Peer = {
  readonly docRef: string;
  readonly doc: Y.Doc;
  readonly awareness: Awareness;
  readonly listeners: Set<(state: CollabState) => void>;
  state: CollabState;
  online: boolean;
  destroyed: boolean;
  readonly detach: () => void;
};

type Message = { readonly to: Peer; readonly run: () => void };

/**
 * An in-memory stand-in for the collaboration server (ADR-0032 client side), for tests and
 * stories: peers in a room exchange Y updates and awareness states directly.
 */
export function createMemoryNetwork(options: MemoryNetworkOptions = {}): MemoryNetwork {
  const manual = options.delivery === 'manual';
  const peers = new Set<Peer>();
  let queue: Message[] = [];

  const others = (peer: Peer): Peer[] =>
    [...peers].filter((p) => p !== peer && p.docRef === peer.docRef && p.online && !p.destroyed);

  const setState = (peer: Peer, patch: Partial<CollabState>): void => {
    const next = { ...peer.state, ...patch };
    if (next.status === peer.state.status && next.synced === peer.state.synced) return;
    peer.state = next;
    for (const listener of [...peer.listeners]) listener({ ...next });
  };

  /** Sends a message to `to`: now, or queued until delivery. */
  const send = (to: Peer, run: () => void): void => {
    if (manual) queue.push({ to, run });
    else run();
  };

  const guarded = (to: Peer, run: () => void) => () => {
    if (!to.destroyed && to.online) run();
  };

  /** Exchanges missing Y state and awareness states between two online peers. */
  const exchange = (a: Peer, b: Peer): void => {
    Y.applyUpdate(b.doc, Y.encodeStateAsUpdate(a.doc, Y.encodeStateVector(b.doc)), NETWORK);
    Y.applyUpdate(a.doc, Y.encodeStateAsUpdate(b.doc, Y.encodeStateVector(a.doc)), NETWORK);
    for (const [from, to] of [
      [a, b],
      [b, a],
    ] as const) {
      // A state removed at the other side keeps the clock it had, so the owner's clock must
      // move on before the state is accepted again.
      const local = from.awareness.getLocalState();
      if (local !== null) from.awareness.setLocalState(local);
      const clients = [...from.awareness.getStates().keys()];
      if (clients.length > 0) {
        applyAwarenessUpdate(to.awareness, encodeAwarenessUpdate(from.awareness, clients), NETWORK);
      }
    }
  };

  /** The join and rejoin handshake: exchange with every online peer of the room, then become synced. */
  const handshake = (peer: Peer): void => {
    send(
      peer,
      guarded(peer, () => {
        for (const other of others(peer)) exchange(peer, other);
        setState(peer, { status: 'connected', synced: true });
      }),
    );
  };

  const connect: CollabConnector = (session: CollabSession): CollabConnection => {
    const { docRef, doc, awareness } = session;
    const onUpdate = (update: Uint8Array, origin: unknown): void => {
      if (origin === NETWORK || peer.destroyed || !peer.online) return;
      for (const other of others(peer)) {
        send(
          other,
          guarded(other, () => {
            Y.applyUpdate(other.doc, update, NETWORK);
          }),
        );
      }
    };
    const onAwareness = (
      changes: { added: number[]; updated: number[]; removed: number[] },
      origin: unknown,
    ): void => {
      if (origin === NETWORK || peer.destroyed || !peer.online) return;
      const clients = [...changes.added, ...changes.updated, ...changes.removed];
      if (clients.length === 0) return;
      const update = encodeAwarenessUpdate(awareness, clients);
      for (const other of others(peer)) {
        send(
          other,
          guarded(other, () => {
            applyAwarenessUpdate(other.awareness, update, NETWORK);
          }),
        );
      }
    };
    doc.on('update', onUpdate);
    awareness.on('update', onAwareness);

    const peer: Peer = {
      docRef,
      doc,
      awareness,
      listeners: new Set(),
      state: { status: 'connecting', synced: false },
      online: true,
      destroyed: false,
      detach: () => {
        doc.off('update', onUpdate);
        awareness.off('update', onAwareness);
      },
    };
    peers.add(peer);
    handshake(peer);

    return {
      get status(): CollabStatus {
        return peer.state.status;
      },
      get synced(): boolean {
        return peer.state.synced;
      },
      subscribe(listener) {
        peer.listeners.add(listener);
        return () => {
          peer.listeners.delete(listener);
        };
      },
      destroy() {
        if (peer.destroyed) return;
        // Tell the room first (the removal is relayed), then leave.
        if (peer.online) removeAwarenessStates(awareness, [doc.clientID], 'destroy');
        peer.destroyed = true;
        peer.detach();
        peers.delete(peer);
        queue = queue.filter((message) => message.to !== peer);
        peer.listeners.clear();
        peer.state = { ...peer.state, status: 'offline' };
      },
    };
  };

  const deliver = (pick: (count: number) => number = () => 0): boolean => {
    if (queue.length === 0) return false;
    const index = Math.min(Math.max(pick(queue.length), 0), queue.length - 1);
    const [message] = queue.splice(index, 1);
    message?.run();
    return true;
  };

  return {
    connect,
    deliver,
    flush() {
      while (deliver()) {
        // Delivered messages can queue more (a rejoin bumps awareness clocks).
      }
    },
    get pending() {
      return queue.length;
    },
    setOnline(doc, online) {
      const peer = [...peers].find((p) => p.doc === doc);
      if (peer === undefined || peer.destroyed || peer.online === online) return;
      if (!online) {
        // Everyone in the room forgets the peer's awareness, and the peer forgets theirs.
        const room = others(peer);
        peer.online = false;
        queue = queue.filter((message) => message.to !== peer);
        for (const other of room) {
          removeAwarenessStates(other.awareness, [peer.doc.clientID], NETWORK);
        }
        const remote = [...peer.awareness.getStates().keys()].filter(
          (id) => id !== peer.doc.clientID,
        );
        removeAwarenessStates(peer.awareness, remote, NETWORK);
        setState(peer, { status: 'offline' });
        return;
      }
      peer.online = true;
      setState(peer, { status: 'connecting' });
      handshake(peer);
    },
  };
}
