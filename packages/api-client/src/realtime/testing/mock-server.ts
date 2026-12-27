/**
 * A test-only mock of the server end of the ADR-0005 socket. `server.WebSocket` is a
 * constructor to hand to `RealtimeClient`; the server records client frames, answers `hello`
 * with `welcome` and `ping` with `pong` (each in a microtask, like a real round trip), and lets
 * a test emit frames, close the socket or refuse connections. Nothing here uses timers.
 */
import type { ClientFrame, ServerFrame } from '../protocol.ts';
import {
  SOCKET_CLOSED,
  SOCKET_CLOSING,
  SOCKET_CONNECTING,
  SOCKET_OPEN,
  type SocketCloseEvent,
  type SocketMessageEvent,
  type WebSocketLike,
} from '../socket.ts';
import { welcomeFrame } from './frames.ts';

type Listener = (ev: { type: string; data?: unknown; code?: number; reason?: string }) => void;

/** One connection attempt. */
export class MockConnection {
  readonly sent: { at: number; frame: ClientFrame }[] = [];
  readonly raw: string[] = [];
  readonly socket: MockWebSocket;
  readonly url: string;

  constructor(socket: MockWebSocket, url: string) {
    this.socket = socket;
    this.url = url;
  }

  get readyState(): number {
    return this.socket.readyState;
  }
}

export interface MockRealtimeServerOptions {
  /** Open sockets on their own (default true). When false, call `server.open()`. */
  autoOpen?: boolean;
  /** Answer `hello` with `welcome` (default true). */
  autoWelcome?: boolean;
  /** Answer `ping` with `pong` (default true). */
  autoPong?: boolean;
  /** `feed_seq` of the automatic `welcome` (default 100). */
  feedSeq?: number;
  serverVersion?: string;
  minClientVersion?: string;
  /** The clock used to stamp received frames (default `Date.now`, which fake timers replace). */
  now?: () => number;
}

/** The mock socket the server hands to the client. */
export class MockWebSocket implements WebSocketLike {
  static readonly CONNECTING = SOCKET_CONNECTING;
  static readonly OPEN = SOCKET_OPEN;
  static readonly CLOSING = SOCKET_CLOSING;
  static readonly CLOSED = SOCKET_CLOSED;

  readyState: number = SOCKET_CONNECTING;
  onopen: ((ev: { type: 'open' }) => void) | null = null;
  onmessage: ((ev: SocketMessageEvent) => void) | null = null;
  onclose: ((ev: SocketCloseEvent) => void) | null = null;
  onerror: ((ev: { type: 'error' }) => void) | null = null;
  readonly url: string;
  private readonly listeners = new Map<string, Set<Listener>>();
  /** @internal */
  readonly connection: MockConnection;
  private readonly server: MockRealtimeServer;

  constructor(server: MockRealtimeServer, url: string) {
    this.server = server;
    this.url = url;
    this.connection = new MockConnection(this, url);
  }

  addEventListener(type: string, listener: Listener): void {
    let set = this.listeners.get(type);
    if (!set) this.listeners.set(type, (set = new Set()));
    set.add(listener);
  }

  removeEventListener(type: string, listener: Listener): void {
    this.listeners.get(type)?.delete(listener);
  }

  send(data: string): void {
    if (this.readyState !== SOCKET_OPEN)
      throw new Error('MockWebSocket: send on a socket that is not open');
    this.server.receive(this.connection, data);
  }

  close(code = 1000, reason = ''): void {
    if (this.readyState === SOCKET_CLOSED || this.readyState === SOCKET_CLOSING) return;
    this.readyState = SOCKET_CLOSING;
    queueMicrotask(() => {
      this.finishClose(code, reason);
    });
  }

  /** @internal */
  dispatchOpen(): void {
    if (this.readyState !== SOCKET_CONNECTING) return;
    this.readyState = SOCKET_OPEN;
    this.onopen?.({ type: 'open' });
    this.emitTo('open', { type: 'open' });
  }

  /** @internal */
  dispatchMessage(data: string): void {
    if (this.readyState !== SOCKET_OPEN) return;
    this.onmessage?.({ data });
    this.emitTo('message', { type: 'message', data });
  }

  /** @internal */
  fail(): void {
    if (this.readyState === SOCKET_CLOSED) return;
    this.onerror?.({ type: 'error' });
    this.emitTo('error', { type: 'error' });
    this.finishClose(1006, '');
  }

  /** @internal */
  finishClose(code: number, reason: string): void {
    if (this.readyState === SOCKET_CLOSED) return;
    this.readyState = SOCKET_CLOSED;
    this.onclose?.({ code, reason });
    this.emitTo('close', { type: 'close', code, reason });
  }

  private emitTo(type: string, ev: Parameters<Listener>[0]): void {
    for (const l of [...(this.listeners.get(type) ?? [])]) l(ev);
  }
}

export class MockRealtimeServer {
  /** The constructor to pass as the client's `WebSocket` option. */
  readonly WebSocket: new (url: string) => MockWebSocket;
  readonly connections: MockConnection[] = [];
  autoOpen: boolean;
  autoWelcome: boolean;
  autoPong: boolean;
  feedSeq: number;
  private refusing = false;

  /** Whether connection attempts currently fail. */
  get isRefusing(): boolean {
    return this.refusing;
  }

  private readonly options: MockRealtimeServerOptions;
  private readonly now: () => number;

  constructor(options: MockRealtimeServerOptions = {}) {
    this.options = options;
    this.autoOpen = options.autoOpen ?? true;
    this.autoWelcome = options.autoWelcome ?? true;
    this.autoPong = options.autoPong ?? true;
    this.feedSeq = options.feedSeq ?? 100;
    this.now = options.now ?? (() => Date.now());
    this.WebSocket = socketClassFor(this);
  }

  /** The newest connection. */
  get connection(): MockConnection | undefined {
    return this.connections.at(-1);
  }

  /** Every client frame of type `t`, over all connections, in order. */
  framesOf<T extends ClientFrame['t']>(t: T): Extract<ClientFrame, { t: T }>[] {
    return this.connections.flatMap((c) =>
      c.sent.map((s) => s.frame).filter((f): f is Extract<ClientFrame, { t: T }> => f.t === t),
    );
  }

  /** Every client frame with its arrival time, over all connections. */
  allFrames(): { at: number; frame: ClientFrame }[] {
    return this.connections.flatMap((c) => c.sent);
  }

  /** Forgets recorded frames (not connections). */
  clearFrames(): void {
    for (const c of this.connections) {
      c.sent.length = 0;
      c.raw.length = 0;
    }
  }

  /** The subscription id the newest connection gave to `topic`, if it subscribed to it. */
  subId(topic: string): string | undefined {
    const c = this.connection;
    if (!c) return undefined;
    let id: string | undefined;
    for (const { frame } of c.sent) {
      if (frame.t === 'hello') {
        for (const s of frame.subs) if (s.topic === topic) id = s.id;
      } else if (frame.t === 'sub' && frame.topic === topic) id = frame.id;
      else if (frame.t === 'unsub' && frame.id === id) id = undefined;
    }
    return id;
  }

  /** Subscription ids of the given topics on the newest connection (unsubscribed ones skipped). */
  subIds(...topics: string[]): string[] {
    return topics.map((t) => this.subId(t)).filter((id): id is string => id !== undefined);
  }

  /** Sends a frame (or a raw string, for malformed input) to the newest open connection. */
  emit(
    frame: ServerFrame | string,
    connection: MockConnection | undefined = this.connection,
  ): void {
    if (!connection) throw new Error('MockRealtimeServer: no connection');
    connection.socket.dispatchMessage(typeof frame === 'string' ? frame : JSON.stringify(frame));
  }

  /** Closes the newest connection from the server side. */
  close(code = 1006, reason = ''): void {
    this.connection?.socket.finishClose(code, reason);
  }

  /** Opens a connection that is still connecting (when `autoOpen` is false). */
  open(connection: MockConnection | undefined = this.connection): void {
    connection?.socket.dispatchOpen();
  }

  /** From now on connection attempts fail (error, then close 1006). */
  refuse(): void {
    this.refusing = true;
  }

  /** Connection attempts succeed again. */
  accept(): void {
    this.refusing = false;
  }

  /** Lets queued microtasks (opens, automatic replies) run. */
  async flush(): Promise<void> {
    for (let i = 0; i < 10; i += 1) await Promise.resolve();
  }

  /** @internal */
  receive(connection: MockConnection, text: string): void {
    connection.raw.push(text);
    let frame: ClientFrame;
    try {
      frame = JSON.parse(text) as ClientFrame;
    } catch {
      return;
    }
    connection.sent.push({ at: this.now(), frame });
    if (frame.t === 'hello' && this.autoWelcome) {
      queueMicrotask(() => {
        this.emit(
          welcomeFrame({
            feed_seq: this.feedSeq,
            ...(this.options.serverVersion === undefined
              ? {}
              : { server_version: this.options.serverVersion }),
            ...(this.options.minClientVersion === undefined
              ? {}
              : { min_client_version: this.options.minClientVersion }),
          }),
          connection,
        );
      });
    } else if (frame.t === 'ping' && this.autoPong) {
      queueMicrotask(() => {
        this.emit({ t: 'pong' }, connection);
      });
    }
  }
}

/** Creates a mock server. */
export function createMockRealtimeServer(options?: MockRealtimeServerOptions): MockRealtimeServer {
  return new MockRealtimeServer(options);
}

function socketClassFor(server: MockRealtimeServer): new (url: string) => MockWebSocket {
  return class extends MockWebSocket {
    constructor(url: string) {
      super(server, url);
      server.connections.push(this.connection);
      queueMicrotask(() => {
        if (server.isRefusing) this.fail();
        else if (server.autoOpen) this.dispatchOpen();
      });
    }
  };
}
