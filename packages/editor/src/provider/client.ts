import { createBackoff, type BackoffOptions } from './backoff.ts';
import { decodeFrame, encodeFrame, type FrameKind } from './frames.ts';
import {
  systemClock,
  type Clock,
  type NoteHandler,
  type NoteLink,
  type WebSocketConstructor,
  type WebSocketLike,
} from './link.ts';
import { createProvider, type WraptYProvider } from './provider.ts';
import type { CollabConnector } from '../collab/types.ts';

export type CollabClientOptions = {
  /** The socket URL, `ws:`/`wss:` or a path on the current origin (`/api/v1/collab`). */
  url: string;
  /** The WebSocket constructor (default: the global one). */
  WebSocket?: WebSocketConstructor;
  /** Time and timers (default: the global ones). */
  clock?: Clock;
  /** A source of numbers in [0, 1) for the backoff jitter (default `Math.random`). */
  random?: () => number;
  /** Reconnect delays (default 500 ms doubling to 30 s, ±20 %). */
  backoff?: Omit<BackoffOptions, 'random'>;
};

export type CollabClient = {
  /** A `CollabConnector` for `RichTextEditor`: `docRef` is the note's UUID. */
  readonly connector: (session: Parameters<CollabConnector>[0]) => WraptYProvider;
  /** Closes the socket and stops reconnecting. Providers are not destroyed; they go offline. */
  close(): void;
};

/** A socket idle this long after its last note is left is closed. */
const IDLE_CLOSE_MS = 60_000;
/** Close 4401: the session is gone, sign in again. */
const UNAUTHENTICATED_CLOSE = 4401;
/**
 * Close 4404: the module is not enabled (an install state, not a fault). It closes every joined
 * note and is not retried by itself; a later explicit join opens a new socket, so a tab works
 * again once Notes is enabled, without a reload.
 */
const UNAVAILABLE_CLOSE = 4404;

function resolveUrl(url: string): string {
  if (/^wss?:\/\//i.test(url)) return url;
  const location = (globalThis as { location?: { href: string } }).location;
  if (location === undefined) return url;
  const resolved = new URL(url, location.href);
  resolved.protocol = resolved.protocol === 'https:' ? 'wss:' : 'ws:';
  return resolved.toString();
}

const asBytes = (data: unknown): Uint8Array | null => {
  if (Object.prototype.toString.call(data) === '[object ArrayBuffer]') {
    return new Uint8Array(data as ArrayBuffer);
  }
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  }
  return null;
};

/**
 * One collaboration socket per client (per tab), shared by every note it has joined (WK2a D8).
 * The socket opens with the first join, closes 60 s after the last leave, and reconnects with
 * backoff after any close but 4401 and 4404, which end every note. 4401 also refuses every later
 * join; after 4404 a later join tries again.
 */
export function createCollabClient(options: CollabClientOptions): CollabClient {
  const clock = options.clock ?? systemClock;
  const Socket = options.WebSocket ?? (globalThis.WebSocket as unknown as WebSocketConstructor);
  const backoffOptions: BackoffOptions = {
    ...options.backoff,
    ...(options.random ? { random: options.random } : {}),
  };
  const backoff = createBackoff(backoffOptions);
  const notes = new Map<string, NoteHandler>();

  let socket: WebSocketLike | null = null;
  let open = false;
  let terminal: string | null = null;
  let stopped = false;
  let reconnectTimer: unknown = null;
  let idleTimer: unknown = null;

  const clear = (handle: unknown): null => {
    if (handle !== null) clock.clearTimeout(handle);
    return null;
  };

  const closeSocket = (): void => {
    reconnectTimer = clear(reconnectTimer);
    if (socket === null) return;
    const closing = socket;
    socket = null;
    open = false;
    try {
      closing.close(1000);
    } catch {
      // Already closed.
    }
  };

  const handleMessage = (data: unknown): void => {
    const bytes = asBytes(data);
    if (bytes === null) return;
    let frame;
    try {
      frame = decodeFrame(bytes);
    } catch {
      return;
    }
    notes.get(frame.noteId)?.frame(frame.kind, frame.payload);
  };

  const handleClose = (code: number): void => {
    socket = null;
    open = false;
    const handlers = [...notes.values()];
    if (code === UNAUTHENTICATED_CLOSE || code === UNAVAILABLE_CLOSE) {
      const reason = code === UNAVAILABLE_CLOSE ? 'unavailable' : 'unauthenticated';
      // Only 4401 stays: the session is gone for good. 4404 ends these notes, not the client.
      if (code === UNAUTHENTICATED_CLOSE) terminal = reason;
      notes.clear();
      reconnectTimer = clear(reconnectTimer);
      for (const handler of handlers) handler.terminal(reason);
      return;
    }
    for (const handler of handlers) handler.socketClosed();
    if (notes.size > 0 && !stopped) {
      reconnectTimer = clear(reconnectTimer);
      reconnectTimer = clock.setTimeout(() => {
        reconnectTimer = null;
        connect();
      }, backoff.next());
    }
  };

  function connect(): void {
    if (
      socket !== null ||
      reconnectTimer !== null ||
      terminal !== null ||
      stopped ||
      notes.size === 0
    ) {
      return;
    }
    const ws = new Socket(resolveUrl(options.url));
    socket = ws;
    ws.binaryType = 'arraybuffer';
    ws.onopen = () => {
      if (socket !== ws) return;
      open = true;
      for (const handler of [...notes.values()]) handler.socketOpened();
    };
    ws.onmessage = (event) => {
      if (socket === ws) handleMessage(event.data);
    };
    ws.onclose = (event) => {
      if (socket === ws) handleClose(event.code);
    };
    ws.onerror = () => {
      // A close event follows every error; it drives the reconnect.
    };
  }

  const attach = (noteId: string, handler: NoteHandler): NoteLink => {
    if (notes.has(noteId)) throw new Error(`note ${noteId} is already joined in this client`);
    let registered = false;
    return {
      start() {
        if (terminal !== null) {
          handler.terminal(terminal);
          return;
        }
        registered = true;
        notes.set(noteId, handler);
        idleTimer = clear(idleTimer);
        connect();
        if (open) handler.socketOpened();
      },
      send(kind: FrameKind, payload: Uint8Array) {
        if (!open || socket === null || notes.get(noteId) !== handler) return false;
        try {
          socket.send(encodeFrame(kind, noteId, payload));
          return true;
        } catch {
          return false;
        }
      },
      joined() {
        backoff.reset();
      },
      release() {
        if (!registered || notes.get(noteId) !== handler) return;
        notes.delete(noteId);
        if (notes.size === 0) {
          reconnectTimer = clear(reconnectTimer);
          idleTimer = clear(idleTimer);
          idleTimer = clock.setTimeout(() => {
            idleTimer = null;
            if (notes.size === 0) closeSocket();
          }, IDLE_CLOSE_MS);
        }
      },
    };
  };

  return {
    connector: (session) =>
      createProvider({
        session,
        clock,
        backoff: createBackoff(backoffOptions),
        attach: (handler) => attach(session.docRef, handler),
      }),
    close() {
      stopped = true;
      idleTimer = clear(idleTimer);
      closeSocket();
    },
  };
}
