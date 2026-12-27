import type { FrameKind } from './frames.ts';

/** The slice of the browser `WebSocket` the client uses; the real one and the test socket fit it. */
export type WebSocketLike = {
  binaryType: string;
  send(data: Uint8Array): void;
  close(code?: number, reason?: string): void;
  onopen: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
};

export type WebSocketConstructor = new (url: string) => WebSocketLike;

/** Timers and time, injected so tests control them. */
export type Clock = {
  now(): number;
  setTimeout(callback: () => void, ms: number): unknown;
  clearTimeout(handle: unknown): void;
};

/** The default clock reads the globals at call time, so fake timers apply. */
export const systemClock: Clock = {
  now: () => Date.now(),
  setTimeout: (callback, ms) => globalThis.setTimeout(callback, ms),
  clearTimeout: (handle) => {
    globalThis.clearTimeout(handle as ReturnType<typeof setTimeout>);
  },
};

/** What the client calls on a note's provider. */
export type NoteHandler = {
  /** The shared socket is open (or was already): send `join`. */
  socketOpened(): void;
  /** The socket closed and will be retried: the session is over, local state is kept. */
  socketClosed(): void;
  /** No session will ever come back (close 4401). */
  terminal(reason: string): void;
  frame(kind: FrameKind, payload: Uint8Array): void;
};

/** What a provider calls on its client. */
export type NoteLink = {
  /** Registers the note and opens the socket if needed; calls `socketOpened` when it is open. */
  start(): void;
  /** Sends a frame for the note; false when the socket is not open. */
  send(kind: FrameKind, payload: Uint8Array): boolean;
  /** The note joined successfully: the reconnect backoff starts again. */
  joined(): void;
  /** The note is left; the socket closes 60 s after the last one. */
  release(): void;
};
