import type { WebSocketLike } from '../provider/link.ts';

/**
 * Runs deliveries in microtasks, so a socket behaves like a network (nothing re-enters the sender)
 * and a test can wait until everything in flight has arrived with `settle()`.
 */
export class Pump {
  private queued = 0;

  /** Runs `task` after the current call stack. */
  post(task: () => void): void {
    this.queued += 1;
    queueMicrotask(() => {
      this.queued -= 1;
      task();
    });
  }

  /** Resolves when no delivery is in flight (deliveries can queue more; those are awaited too). */
  async settle(): Promise<void> {
    while (this.queued > 0) await Promise.resolve();
    // One more turn lets promise continuations that the last delivery released run.
    await Promise.resolve();
    while (this.queued > 0) await Promise.resolve();
  }
}

/** The server's end of a test socket. */
export type ServerEnd = {
  /** Frames from the client. */
  onMessage: ((data: Uint8Array) => void) | null;
  /** The client closed the socket, or the network lost it. */
  onClose: ((code: number) => void) | null;
  readonly open: boolean;
  send(data: Uint8Array): void;
  /** Closes with `code`; the client's `onclose` runs with it. */
  close(code: number): void;
  /** Closes abruptly (code 1006, no closing handshake). */
  drop(): void;
};

const CONNECTING = 0;
const OPEN = 1;
const CLOSING = 2;
const CLOSED = 3;

const toBytes = (data: unknown): Uint8Array => {
  if (data instanceof Uint8Array) return new Uint8Array(data);
  if (ArrayBuffer.isView(data)) {
    return new Uint8Array(data.buffer.slice(data.byteOffset, data.byteOffset + data.byteLength));
  }
  throw new TypeError('the test socket carries binary frames only');
};

/**
 * An in-memory `WebSocket` (the client's end). It opens on the next microtask; `send` before that
 * throws, like a browser's. Frames arrive as `ArrayBuffer`s.
 */
export class TestSocket implements WebSocketLike {
  static readonly CONNECTING = CONNECTING;
  static readonly OPEN = OPEN;
  static readonly CLOSING = CLOSING;
  static readonly CLOSED = CLOSED;

  binaryType = 'blob';
  readyState = CONNECTING;
  onopen: ((event: Event) => void) | null = null;
  onmessage: ((event: MessageEvent) => void) | null = null;
  onclose: ((event: CloseEvent) => void) | null = null;
  onerror: ((event: Event) => void) | null = null;

  private readonly end: ServerEnd & { deliver(data: Uint8Array): void };

  constructor(
    readonly url: string,
    private readonly pump: Pump,
    attach: (end: ServerEnd) => void,
  ) {
    // eslint-disable-next-line @typescript-eslint/no-this-alias
    const socket = this;
    const end = {
      onMessage: null as ServerEnd['onMessage'],
      onClose: null as ServerEnd['onClose'],
      get open() {
        return socket.readyState === OPEN;
      },
      send(data: Uint8Array) {
        const bytes = new Uint8Array(data);
        pump.post(() => {
          if (socket.readyState !== OPEN) return;
          const buffer = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength);
          socket.onmessage?.({ data: buffer } as unknown as MessageEvent);
        });
      },
      close(code: number) {
        pump.post(() => {
          socket.finish(code, false);
        });
      },
      drop() {
        pump.post(() => {
          socket.finish(1006, false);
        });
      },
      deliver(data: Uint8Array) {
        if (socket.readyState === OPEN || socket.readyState === CLOSING) end.onMessage?.(data);
      },
    };
    this.end = end;
    attach(end);
    pump.post(() => {
      if (this.readyState !== CONNECTING) return;
      this.readyState = OPEN;
      this.onopen?.({} as Event);
    });
  }

  send(data: Uint8Array): void {
    if (this.readyState !== OPEN) throw new Error('InvalidStateError: the test socket is not open');
    const bytes = toBytes(data);
    this.pump.post(() => {
      this.end.deliver(bytes);
    });
  }

  close(code = 1000): void {
    if (this.readyState >= CLOSING) return;
    this.readyState = CLOSING;
    this.pump.post(() => {
      this.finish(code, true);
    });
  }

  /** Ends the socket: the client always sees `onclose`; the server only when the client closed. */
  private finish(code: number, byClient: boolean): void {
    if (this.readyState === CLOSED) return;
    this.readyState = CLOSED;
    if (byClient) this.end.onClose?.(code);
    this.onclose?.({ code, reason: '', wasClean: code === 1000 } as unknown as CloseEvent);
  }
}

/** A connected client socket and its server end, for tests of the client alone. */
export function createTestSocketPair(pump: Pump = new Pump()): {
  client: TestSocket;
  server: ServerEnd;
  pump: Pump;
} {
  let server: ServerEnd | undefined;
  const client = new TestSocket('ws://collab.example/api/v1/collab', pump, (end) => {
    server = end;
  });
  if (server === undefined) throw new Error('unreachable: the end is attached synchronously');
  return { client, server, pump };
}
