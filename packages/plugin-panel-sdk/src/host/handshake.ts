import { HELLO_TYPE, PROTOCOL_VERSION, type HelloMessage } from '../protocol.ts';

/** The part of a frame's `contentWindow` that the handshake uses. */
export interface FrameWindowLike {
  postMessage(message: unknown, targetOrigin: string, transfer: Transferable[]): void;
}

/** What {@link createHandshake} returns: the host's end of the channel and the nonce to expect. */
export interface Handshake {
  /** The host's port. Pass it to `createHostRouter` with `nonce`. */
  port: MessagePort;
  /** The nonce every later message must carry. */
  nonce: string;
}

function randomNonce(): string {
  const bytes = new Uint8Array(16);
  crypto.getRandomValues(bytes);
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}

/**
 * Starts the handshake with a panel frame. Creates a `MessageChannel`, posts
 * `{ type: 'wrapt.hello', v: 1, nonce }` to the frame with the second port transferred, and
 * returns the first port and the nonce.
 *
 * The target origin is `'*'` because a sandboxed frame has the opaque origin `"null"`; the message
 * holds only a random nonce and a port. Call it on every frame `load`, close the previous router
 * first, and never reuse a nonce.
 *
 * @param frameWindow The frame's `contentWindow`.
 * @param makeNonce Nonce source. Default: 16 random bytes as hex.
 */
export function createHandshake(
  frameWindow: FrameWindowLike,
  makeNonce: () => string = randomNonce,
): Handshake {
  const channel = new MessageChannel();
  const nonce = makeNonce();
  const hello: HelloMessage = { type: HELLO_TYPE, v: PROTOCOL_VERSION, nonce };
  frameWindow.postMessage(hello, '*', [channel.port2]);
  return { port: channel.port1, nonce };
}
