/** The part of the browser `WebSocket` the realtime client uses, so tests can inject a mock. */

export interface SocketMessageEvent {
  data: unknown;
}
export interface SocketCloseEvent {
  code: number;
  reason?: string;
}

/** `readyState` values of the browser `WebSocket`. */
export const SOCKET_CONNECTING = 0;
export const SOCKET_OPEN = 1;
export const SOCKET_CLOSING = 2;
export const SOCKET_CLOSED = 3;

/* The handler properties take `any` events so the native `WebSocket` (whose handlers are typed
 * with DOM event classes) is assignable to this interface. */
/* eslint-disable @typescript-eslint/no-explicit-any */
export interface WebSocketLike {
  readonly readyState: number;
  send(data: string): void;
  close(code?: number, reason?: string): void;
  onopen: ((this: never, ev: any) => unknown) | null;
  onmessage: ((this: never, ev: any) => unknown) | null;
  onclose: ((this: never, ev: any) => unknown) | null;
  onerror: ((this: never, ev: any) => unknown) | null;
}
/* eslint-enable @typescript-eslint/no-explicit-any */

export type WebSocketConstructor = new (url: string) => WebSocketLike;
