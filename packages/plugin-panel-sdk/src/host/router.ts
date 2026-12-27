import {
  MAX_MESSAGE_BYTES,
  PROTOCOL_VERSION,
  isRecord,
  isRequestType,
  serializedSize,
  type ErrorCode,
  type EventEnvelope,
  type MessagePortLike,
  type RequestType,
  type ResponseEnvelope,
  type Theme,
} from '../protocol.ts';

/** An error a handler throws to answer a request with a specific code and message. */
export class HostError extends Error {
  readonly code: ErrorCode;

  constructor(code: ErrorCode, message: string) {
    super(message);
    this.name = 'HostError';
    this.code = code;
  }
}

/** Handles one request type. Returns the response payload or throws a {@link HostError}. */
export type HostHandler = (payload: unknown) => Promise<unknown>;

/** Options of {@link createHostRouter}. */
export interface HostRouterOptions {
  /** The host's end of the channel. */
  port: MessagePortLike;
  /** The nonce from the handshake; messages with another nonce are ignored silently. */
  nonce: string;
  /** One handler per request type. A type without a handler is answered with `unknown_type`. */
  handlers: Partial<Record<RequestType, HostHandler>>;
  /** Called once when the router is closed. */
  onClose?: () => void;
}

/** A running router. */
export interface HostRouter {
  /** Pushes the theme to the panel. */
  push(name: 'theme', value: Theme): void;
  /** Closes the port and ignores everything afterwards. Safe to call more than once. */
  close(): void;
}

/**
 * Validates every message on the port and dispatches it to a handler.
 *
 * A message must be an object with the expected nonce (else it is ignored without an answer), a
 * string id and `v === 1`, a type from the allow-list and at most 64 KiB serialized. The response
 * carries the request's id. A handler that throws something other than {@link HostError} is
 * answered with a generic `unavailable`; the raw error text never reaches the panel.
 *
 * @param options The port, the nonce, the handlers and an optional close callback.
 */
export function createHostRouter(options: HostRouterOptions): HostRouter {
  const { port, nonce, handlers, onClose } = options;
  let closed = false;
  let pushSequence = 0;

  const send = (message: ResponseEnvelope | EventEnvelope): boolean => {
    if (closed) {
      return false;
    }
    try {
      port.postMessage(message);
      return true;
    } catch {
      return false;
    }
  };

  const respondError = (id: string, code: ErrorCode, message: string): void => {
    send({
      v: PROTOCOL_VERSION,
      id,
      type: 'response',
      nonce,
      ok: false,
      error: { code, message },
    });
  };

  const respondOk = (id: string, payload: unknown): void => {
    const sent = send({
      v: PROTOCOL_VERSION,
      id,
      type: 'response',
      nonce,
      ok: true,
      ...(payload === undefined ? {} : { payload }),
    });
    if (!sent) {
      // The result could not be posted (it cannot be cloned): answer instead of leaving the panel
      // waiting for its timeout.
      respondError(id, 'unavailable', 'The request could not be answered.');
    }
  };

  const handle = async (data: unknown): Promise<void> => {
    if (!isRecord(data) || data['nonce'] !== nonce) {
      return;
    }
    const id = data['id'];
    if (typeof id !== 'string') {
      return;
    }
    if (data['v'] !== PROTOCOL_VERSION) {
      respondError(id, 'bad_message', 'Unsupported protocol version.');
      return;
    }
    const type = data['type'];
    const handler = isRequestType(type) ? handlers[type] : undefined;
    if (handler === undefined) {
      respondError(id, 'unknown_type', 'Unknown request type.');
      return;
    }
    const size = serializedSize(data);
    if (size === null) {
      respondError(id, 'bad_message', 'The message cannot be read.');
      return;
    }
    if (size > MAX_MESSAGE_BYTES) {
      respondError(id, 'too_large', 'The message is larger than 64 KiB.');
      return;
    }
    let result: unknown;
    try {
      result = await handler(data['payload']);
    } catch (error) {
      if (error instanceof HostError) {
        respondError(id, error.code, error.message);
      } else {
        respondError(id, 'unavailable', 'The host could not handle the request.');
      }
      return;
    }
    respondOk(id, result);
  };

  const listener = (event: { data: unknown }): void => {
    if (closed) {
      return;
    }
    void handle(event.data);
  };

  port.addEventListener('message', listener);
  port.start?.();

  return {
    push: (name, value) => {
      pushSequence += 1;
      send({
        v: PROTOCOL_VERSION,
        id: `e${String(pushSequence)}`,
        type: 'event',
        nonce,
        name,
        payload: value,
      });
    },
    close: () => {
      if (closed) {
        return;
      }
      closed = true;
      port.removeEventListener('message', listener);
      port.close();
      onClose?.();
    },
  };
}
