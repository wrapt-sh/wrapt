import * as decoding from 'lib0/decoding';
import * as encoding from 'lib0/encoding';
import {
  applyAwarenessUpdate,
  Awareness,
  encodeAwarenessUpdate,
  removeAwarenessStates,
} from 'y-protocols/awareness';
import * as Y from 'yjs';
import { jsonToYDoc, type DocJSON } from '../collab/ydoc.ts';
import {
  decodeFrame,
  decodeSyncMessage,
  encodeControl,
  encodeFrame,
  encodeSyncMessage,
  type ClosedReason,
  type FrameKind,
  type Role,
  type ServerControl,
} from '../provider/frames.ts';
import type { WebSocketConstructor } from '../provider/link.ts';
import { Pump, TestSocket, type ServerEnd } from './test-socket.ts';

/** The roles a note grants; viewers and commenters join read-only. `null` removes access. */
export type NoteRole = Role;

export type CollabTestServerOptions = {
  /** `auto` (default): `persisted` follows `flushMs` after a frame. `manual`: only `ack()`. */
  acks?: 'auto' | 'manual';
  /** The simulated flush delay in `auto` mode (default 250 ms), measured on the global timers. */
  flushMs?: number;
  /** The role of a user nobody called `setRole` for (default `editor`; `null` removes access). */
  defaultRole?: NoteRole | null;
};

/** What `accept` needs of a foreign transport. */
export type CollabTransport = {
  send(data: Uint8Array): void;
  close(code: number): void;
};

/** What `accept` returns: the transport's incoming side. */
export type CollabConnectionHandle = {
  /** A binary frame from the client. Ignored once the connection is closed. */
  message(data: ArrayBuffer | Uint8Array): void;
  /** The transport ended (any code); repeating it is harmless. */
  closed(): void;
};

/** One frame the server received, for assertions. */
export type ReceivedFrame = {
  userId: string;
  noteId: string;
  kind: FrameKind;
  /** For sync frames. */
  sync?: 'step1' | 'step2' | 'update';
  /** For control frames: the `t` field. */
  t?: string;
  /** For sync frames that count: the number the server gave it in this join. */
  frame?: number;
  /** A read-only session's write, a spoofed awareness state or a frame of an unjoined note. */
  dropped?: boolean;
};

export type CollabTestServer = {
  /** Creates (or replaces the content of) a note's document from ProseMirror JSON. */
  seed(noteId: string, json?: DocJSON): void;
  /** The server's Y.Doc of a note. Changes made to it are relayed to every session. */
  doc(noteId: string): Y.Doc;
  /** The role of a user on a note; sessions of that user are re-evaluated with a `joined` frame. */
  setRole(noteId: string, userId: string, role: NoteRole | null): void;
  /** A `WebSocket` constructor for `createCollabClient`: each instance is a connection of `userId`. */
  socketFactory(userId: string): WebSocketConstructor;
  /**
   * The server end of a connection of `userId` over a transport you own (an MSW `client`, a real
   * socket): frames the server sends go to `transport.send`, a server-side close to
   * `transport.close(code)`. Feed the client's frames to `message` and call `closed` when the
   * transport ends. Deliveries are synchronous; the transport decides when the client sees them.
   */
  accept(userId: string, transport: CollabTransport): CollabConnectionHandle;
  /** Sends `persisted` (manual mode, or early in auto mode); `upto` defaults to all frames so far. */
  ack(noteId: string, userId: string, upto?: number): void;
  /** Ends the note's sessions (of one user, or all) with `closed{reason}`. */
  close(noteId: string, reason: ClosedReason, userId?: string): void;
  /** Loses the user's sockets abruptly (close code 1006 at the client). */
  dropSocket(userId: string): void;
  /** Closes the user's sockets with `code`. */
  closeSocket(userId: string, code: number): void;
  /**
   * The user's next `count` SyncStep2 or Update frames (default 1) each end its session with
   * `closed{resync}`, unapplied.
   */
  refuseNextFrame(userId: string, count?: number): void;
  /** Sends any control message to the user's connections (for the note). */
  sendControl(userId: string, noteId: string, message: Record<string, unknown>): void;
  /** Puts an awareness state into a note (a synthetic agent entry, say); `null` removes it. */
  setAwareness(noteId: string, clientId: number, state: Record<string, unknown> | null): void;
  /** Every frame received, in order. */
  readonly received: ReceivedFrame[];
  /** The Update and SyncStep2 frames counted in the user's current session on the note. */
  frameCount(noteId: string, userId: string): number;
  /** Open connections of a user (or all). */
  socketCount(userId?: string): number;
  /** Resolves when nothing is in flight on the simulated network. */
  settle(): Promise<void>;
  /** Closes every connection and clears timers. */
  dispose(): void;
};

type Note = {
  id: string;
  doc: Y.Doc;
  awareness: Awareness;
  roles: Map<string, NoteRole | null>;
  version: number;
  injectedClocks: Map<number, number>;
};

type Connection = { userId: string; end: ServerEnd; sessions: Map<string, Session> };

type Session = {
  connection: Connection;
  note: Note;
  role: NoteRole;
  readOnly: boolean;
  frames: number;
  acked: number;
  timer: unknown;
  clientIds: Set<number>;
  /** The first SyncStep2 after a join may be larger than an Update (the Rust leader's limits). */
  firstStep2Pending: boolean;
};

/** The leader's limits (`collab/config.rs`): Updates 2 MB, the first SyncStep2 20 MB, awareness 8 KB. */
const MAX_UPDATE_BYTES = 2 * 1024 * 1024;
const MAX_FIRST_SYNC_BYTES = 20 * 1024 * 1024;
const MAX_AWARENESS_BYTES = 8 * 1024;
const NIL_NOTE = '00000000-0000-0000-0000-000000000000';

const isReadOnly = (role: NoteRole): boolean => role === 'viewer' || role === 'commenter';
const EMPTY_DOC: DocJSON = { type: 'doc', content: [{ type: 'paragraph' }] };
const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value);

/**
 * The server side of the collaboration protocol (WK2a D7 to D9) in TypeScript, for tests, stories
 * and the mock app. The Rust leader is the authority; this is a stand-in with the same observable
 * rules.
 */
export function createCollabTestServer(options: CollabTestServerOptions = {}): CollabTestServer {
  const manual = options.acks === 'manual';
  const flushMs = options.flushMs ?? 250;
  const defaultRole = options.defaultRole === undefined ? 'editor' : options.defaultRole;
  const pump = new Pump();
  const notes = new Map<string, Note>();
  const connections = new Set<Connection>();
  const refuse = new Map<string, number>();
  const received: ReceivedFrame[] = [];

  const sessionsOf = (note: Note): Session[] =>
    [...connections].flatMap((c) => {
      const session = c.sessions.get(note.id);
      return session === undefined ? [] : [session];
    });

  const sendFrame = (c: Connection, kind: FrameKind, noteId: string, payload: Uint8Array): void => {
    if (c.end.open) c.end.send(encodeFrame(kind, noteId, payload));
  };
  const sendControlTo = (c: Connection, noteId: string, message: object): void => {
    sendFrame(c, 'control', noteId, encodeControl(message as ServerControl));
  };

  const createNote = (noteId: string): Note => {
    const doc = new Y.Doc();
    const awareness = new Awareness(doc);
    awareness.destroy(); // stops its timers; the states map keeps working
    const note: Note = {
      id: noteId,
      doc,
      awareness,
      roles: new Map(),
      version: 0,
      injectedClocks: new Map(),
    };
    doc.on('update', (update: Uint8Array, origin: unknown) => {
      note.version += 1;
      const payload = encodeSyncMessage({ type: 'update', data: update });
      for (const session of sessionsOf(note)) {
        if (origin !== session) sendFrame(session.connection, 'sync', noteId, payload);
      }
    });
    notes.set(noteId, note);
    return note;
  };

  const roleOf = (note: Note, userId: string): NoteRole | null =>
    note.roles.has(userId) ? (note.roles.get(userId) ?? null) : defaultRole;

  const relayAwareness = (note: Note, payload: Uint8Array, except?: Session): void => {
    for (const session of sessionsOf(note)) {
      if (session !== except) sendFrame(session.connection, 'awareness', note.id, payload);
    }
  };

  const endSession = (session: Session): void => {
    if (session.connection.sessions.get(session.note.id) !== session) return;
    globalThis.clearTimeout(session.timer as ReturnType<typeof setTimeout>);
    session.connection.sessions.delete(session.note.id);
    const ids = [...session.clientIds];
    if (ids.length > 0) {
      removeAwarenessStates(session.note.awareness, ids, 'leave');
      relayAwareness(session.note, encodeAwarenessUpdate(session.note.awareness, ids));
    }
  };

  const joinedMessage = (session: Session): ServerControl => ({
    t: 'joined',
    role: session.role,
    read_only: session.readOnly,
    doc_version: session.note.version,
  });

  const join = (c: Connection, noteId: string): void => {
    const note = notes.get(noteId);
    if (note === undefined) {
      sendControlTo(c, noteId, { t: 'closed', reason: 'not_found' });
      return;
    }
    // A second `join` of a joined note changes nothing (`socket.rs` `start_join`).
    if (c.sessions.has(noteId)) return;
    const role = roleOf(note, c.userId);
    if (role === null) {
      sendControlTo(c, noteId, { t: 'closed', reason: 'removed' });
      return;
    }
    const session: Session = {
      connection: c,
      note,
      role,
      readOnly: isReadOnly(role),
      frames: 0,
      acked: 0,
      timer: undefined,
      clientIds: new Set(),
      firstStep2Pending: true,
    };
    c.sessions.set(noteId, session);
    sendControlTo(c, noteId, joinedMessage(session));
    sendFrame(
      c,
      'sync',
      noteId,
      encodeSyncMessage({ type: 'step1', data: Y.encodeStateVector(note.doc) }),
    );
    const clients = [...note.awareness.getStates().keys()];
    if (clients.length > 0) {
      sendFrame(c, 'awareness', noteId, encodeAwarenessUpdate(note.awareness, clients));
    }
    if (session.readOnly) sendControlTo(c, noteId, { t: 'read_only', reason: 'role' });
  };

  const persist = (session: Session, upto: number): void => {
    if (session.connection.sessions.get(session.note.id) !== session) return;
    session.acked = Math.max(session.acked, upto);
    sendControlTo(session.connection, session.note.id, { t: 'persisted', upto });
  };

  const scheduleAck = (session: Session): void => {
    if (manual || session.timer !== undefined) return;
    session.timer = globalThis.setTimeout(() => {
      session.timer = undefined;
      persist(session, session.frames);
    }, flushMs);
  };

  /** Keeps the entries a session may send: states of its own user, removals of its own clients. */
  const filterAwareness = (session: Session, payload: Uint8Array): Uint8Array | null => {
    const kept: { id: number; clock: number; json: string }[] = [];
    try {
      const decoder = decoding.createDecoder(payload);
      const count = decoding.readVarUint(decoder);
      for (let i = 0; i < count; i += 1) {
        const id = decoding.readVarUint(decoder);
        const clock = decoding.readVarUint(decoder);
        const json = decoding.readVarString(decoder);
        const state: unknown = JSON.parse(json);
        if (state === null) {
          if (session.clientIds.has(id)) kept.push({ id, clock, json });
        } else if (
          isRecord(state) &&
          isRecord(state['user']) &&
          state['user']['id'] === session.connection.userId
        ) {
          session.clientIds.add(id);
          kept.push({ id, clock, json });
        }
      }
    } catch {
      return null;
    }
    if (kept.length === 0) return null;
    const encoder = encoding.createEncoder();
    encoding.writeVarUint(encoder, kept.length);
    for (const entry of kept) {
      encoding.writeVarUint(encoder, entry.id);
      encoding.writeVarUint(encoder, entry.clock);
      encoding.writeVarString(encoder, entry.json);
    }
    return encoding.toUint8Array(encoder);
  };

  /** The `t` of a client control message; `null` when it is not a JSON object with a string `t`. */
  const controlType = (payload: Uint8Array): string | null => {
    try {
      const value: unknown = JSON.parse(new TextDecoder('utf-8', { fatal: true }).decode(payload));
      return isRecord(value) && typeof value['t'] === 'string' ? value['t'] : null;
    } catch {
      return null;
    }
  };

  const handle = (c: Connection, data: Uint8Array): void => {
    let frame;
    try {
      frame = decodeFrame(data);
    } catch {
      // A frame the leader cannot parse ends the socket (1003).
      cleanup(c);
      c.end.close(1003);
      return;
    }
    const { noteId, payload } = frame;
    const log: ReceivedFrame = { userId: c.userId, noteId, kind: frame.kind };
    received.push(log);
    const session = c.sessions.get(noteId);

    if (frame.kind === 'control') {
      const type = controlType(payload);
      if (type === null) {
        sendControlTo(c, noteId, { t: 'error', code: 'bad_control' });
        return;
      }
      log.t = type;
      if (type === 'join') {
        if (noteId === NIL_NOTE) sendControlTo(c, noteId, { t: 'error', code: 'bad_note' });
        else join(c, noteId);
      } else if (type === 'leave' && session !== undefined) endSession(session);
      return;
    }

    if (session === undefined) {
      log.dropped = true;
      if (frame.kind === 'sync') sendControlTo(c, noteId, { t: 'error', code: 'not_joined' });
      return;
    }

    if (frame.kind === 'awareness') {
      if (payload.length > MAX_AWARENESS_BYTES) {
        log.dropped = true;
        return;
      }
      const filtered = filterAwareness(session, payload);
      if (filtered === null) {
        log.dropped = true;
        return;
      }
      applyAwarenessUpdate(session.note.awareness, filtered, session);
      relayAwareness(session.note, filtered, session);
      return;
    }

    let message;
    try {
      message = decodeSyncMessage(payload);
    } catch {
      if (!session.readOnly) {
        endSession(session);
        sendControlTo(c, noteId, { t: 'closed', reason: 'resync' });
      }
      return;
    }
    log.sync = message.type;
    if (message.type === 'step1') {
      let diff;
      try {
        diff = Y.encodeStateAsUpdate(session.note.doc, message.data);
      } catch {
        return;
      }
      sendFrame(c, 'sync', noteId, encodeSyncMessage({ type: 'step2', data: diff }));
      return;
    }
    // Every Update and SyncStep2 counts, a read-only session's too (`actor.rs` `frame`).
    session.frames += 1;
    log.frame = session.frames;
    const first = message.type === 'step2' && session.firstStep2Pending;
    if (message.type === 'step2') session.firstStep2Pending = false;
    if (session.readOnly) {
      // Dropped; there is nothing to save, so the frame is covered at once.
      log.dropped = true;
      persist(session, session.frames);
      return;
    }
    const refusals = refuse.get(c.userId) ?? 0;
    if (refusals > 0) {
      if (refusals === 1) refuse.delete(c.userId);
      else refuse.set(c.userId, refusals - 1);
      log.dropped = true;
      endSession(session);
      sendControlTo(c, noteId, { t: 'closed', reason: 'resync' });
      return;
    }
    if (message.data.length > (first ? MAX_FIRST_SYNC_BYTES : MAX_UPDATE_BYTES)) {
      log.dropped = true;
      endSession(session);
      sendControlTo(c, noteId, { t: 'closed', reason: 'resync' });
      return;
    }
    Y.applyUpdate(session.note.doc, message.data, session);
    scheduleAck(session);
  };

  const openConnection = (userId: string, end: ServerEnd): void => {
    const c: Connection = { userId, end, sessions: new Map() };
    connections.add(c);
    end.onMessage = (data) => {
      handle(c, data);
    };
    end.onClose = () => {
      cleanup(c);
    };
  };

  const cleanup = (c: Connection): void => {
    for (const session of [...c.sessions.values()]) endSession(session);
    connections.delete(c);
  };

  const connectionsOf = (userId: string): Connection[] =>
    [...connections].filter((c) => c.userId === userId);

  const noteOf = (noteId: string): Note => {
    const note = notes.get(noteId);
    if (note === undefined) throw new Error(`unknown note ${noteId}; seed it first`);
    return note;
  };

  return {
    seed(noteId, json = EMPTY_DOC) {
      const note = notes.get(noteId) ?? createNote(noteId);
      jsonToYDoc(json, note.doc);
      note.version = 0;
    },
    doc: (noteId) => noteOf(noteId).doc,
    setRole(noteId, userId, role) {
      const note = noteOf(noteId);
      note.roles.set(userId, role);
      for (const session of sessionsOf(note)) {
        if (session.connection.userId !== userId) continue;
        if (role === null) {
          endSession(session);
          sendControlTo(session.connection, noteId, { t: 'closed', reason: 'removed' });
          continue;
        }
        const wasReadOnly = session.readOnly;
        const changed = session.role !== role || wasReadOnly !== isReadOnly(role);
        session.role = role;
        session.readOnly = isReadOnly(role);
        // The leader says `joined` again only when the role or the access changed, and
        // `read_only{role}` when the session turned read-only (`socket.rs` `apply_access`).
        if (!changed) continue;
        sendControlTo(session.connection, noteId, joinedMessage(session));
        if (session.readOnly && !wasReadOnly) {
          sendControlTo(session.connection, noteId, { t: 'read_only', reason: 'role' });
        }
      }
    },
    accept(userId, transport) {
      let open = true;
      const end: ServerEnd = {
        onMessage: null,
        onClose: null,
        get open() {
          return open;
        },
        send(data) {
          if (open) transport.send(data);
        },
        close(code) {
          if (!open) return;
          open = false;
          transport.close(code);
        },
        drop() {
          if (!open) return;
          open = false;
          transport.close(1006);
        },
      };
      openConnection(userId, end);
      return {
        message(data) {
          if (!open) return;
          end.onMessage?.(new Uint8Array(data));
        },
        closed() {
          if (!open) return;
          open = false;
          end.onClose?.(1000);
        },
      };
    },
    socketFactory(userId) {
      return class extends TestSocket {
        constructor(url: string) {
          super(url, pump, (end) => {
            openConnection(userId, end);
          });
        }
      };
    },
    ack(noteId, userId, upto) {
      for (const c of connectionsOf(userId)) {
        const session = c.sessions.get(noteId);
        if (session !== undefined) persist(session, upto ?? session.frames);
      }
    },
    close(noteId, reason, userId) {
      for (const session of sessionsOf(noteOf(noteId))) {
        if (userId !== undefined && session.connection.userId !== userId) continue;
        endSession(session);
        sendControlTo(session.connection, noteId, { t: 'closed', reason });
      }
    },
    dropSocket(userId) {
      for (const c of connectionsOf(userId)) {
        cleanup(c);
        c.end.drop();
      }
    },
    closeSocket(userId, code) {
      for (const c of connectionsOf(userId)) {
        cleanup(c);
        c.end.close(code);
      }
    },
    refuseNextFrame(userId, count = 1) {
      refuse.set(userId, count);
    },
    sendControl(userId, noteId, message) {
      for (const c of connectionsOf(userId)) sendControlTo(c, noteId, message);
    },
    setAwareness(noteId, clientId, state) {
      const note = noteOf(noteId);
      const clock = (note.injectedClocks.get(clientId) ?? 0) + 1;
      note.injectedClocks.set(clientId, clock);
      const encoder = encoding.createEncoder();
      encoding.writeVarUint(encoder, 1);
      encoding.writeVarUint(encoder, clientId);
      encoding.writeVarUint(encoder, clock);
      encoding.writeVarString(encoder, JSON.stringify(state));
      const payload = encoding.toUint8Array(encoder);
      applyAwarenessUpdate(note.awareness, payload, 'injected');
      relayAwareness(note, payload);
    },
    received,
    frameCount: (noteId, userId) =>
      connectionsOf(userId).reduce(
        (max, c) => Math.max(max, c.sessions.get(noteId)?.frames ?? 0),
        0,
      ),
    socketCount: (userId) =>
      userId === undefined ? connections.size : connectionsOf(userId).length,
    settle: () => pump.settle(),
    dispose() {
      for (const c of [...connections]) {
        cleanup(c);
        c.end.drop();
      }
      for (const note of notes.values()) note.doc.destroy();
      notes.clear();
    },
  };
}
