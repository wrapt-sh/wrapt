import { createApiClient } from '@wrapt/api-client/client';
import { toApiError } from '@wrapt/api-client/query';
import { CONSOLE_SUBPROTOCOL, isWindowName, parseGatewayFrame } from './frames';
import type {
  ClientFrame,
  ConsoleTicket,
  ErrorCode,
  GatewayFrame,
  GetTicket,
  StatusFrame,
} from './frames';

export type ConnectionState = 'connecting' | 'open' | 'reconnecting' | 'catching_up' | 'stopped';
export interface ConsoleError {
  code: ErrorCode;
  status?: number;
  /** Why the server gives no ticket, in its own words, for the person to read. */
  reason?: string;
  cause?: unknown;
}
export interface ConsoleConnectionEvents {
  state: ConnectionState;
  output: Uint8Array;
  mode: Extract<GatewayFrame, { t: 'mode' }>;
  status: StatusFrame;
  /** The window this connection shows now; a reconnect asks for it again (OS5c-3). */
  selected: Extract<GatewayFrame, { t: 'selected' }>;
  exit: Extract<GatewayFrame, { t: 'exit' }>;
  error: ConsoleError;
}
export interface ConsoleConnectionOptions {
  threadKey: string;
  getTicket?: GetTicket;
  createWebSocket?: (url: string, protocol: string) => WebSocket;
  /** Returns a cancellation function; the default uses setTimeout. */
  schedule?: (callback: () => void, delayMs: number) => () => void;
}

/** An HTTP failure issuing a ticket; 403/404/409 stop automatic retries. */
export class ConsoleTicketError extends Error {
  readonly status: number;
  /** The `detail` of the server's problem, when it gave one. */
  readonly reason: string | undefined;
  constructor(status: number, reason?: string) {
    super(`Console ticket request failed (${String(status)})`);
    this.name = 'ConsoleTicketError';
    this.status = status;
    this.reason = reason;
  }
}

/**
 * Standalone cookie-session transport. The shell can inject getTicket to reuse its bootstrap
 * and CSRF state; the default fetches a current CSRF token through the shared typed API client.
 */
export const getConsoleTicket: GetTicket = async (threadKey) => {
  const baseUrl = globalThis.location.origin;
  const bootstrap = await createApiClient({ baseUrl }).GET('/api/v1/bootstrap', {
    credentials: 'same-origin',
  });
  if (!bootstrap.data) throw new ConsoleTicketError(bootstrap.response.status);
  const csrfToken = bootstrap.data.csrf_token;
  const api = createApiClient({ baseUrl, csrfToken: () => csrfToken });
  const result = await api.POST('/api/v1/threads/{key}/console/ticket', {
    params: { path: { key: threadKey } },
    body: { kind: 'console' },
    credentials: 'same-origin',
  });
  if (!result.data)
    throw new ConsoleTicketError(result.response.status, toApiError(result).problem?.detail);
  return result.data;
};

/** One dedicated browser console socket. Input is sent immediately or dropped, never queued. */
export class ConsoleConnection {
  readonly #options: ConsoleConnectionOptions;
  readonly #events = new EventTarget();
  #state: ConnectionState = 'connecting';
  #readOnly = true;
  #socket: WebSocket | undefined;
  #cancelRetry: (() => void) | undefined;
  #generation = 0;
  #backoff = 250;
  #started = false;
  #disposed = false;
  #size: string | undefined;
  #window: string | undefined;

  constructor(options: ConsoleConnectionOptions) {
    this.#options = options;
  }

  get state(): ConnectionState {
    return this.#state;
  }
  get readOnly(): boolean {
    return this.#readOnly;
  }
  get interactive(): boolean {
    return this.#state === 'open' && !this.#readOnly;
  }

  /** Subscribe to typed protocol events. The returned function removes this subscription. */
  on<K extends keyof ConsoleConnectionEvents>(
    type: K,
    listener: (value: ConsoleConnectionEvents[K]) => void,
  ): () => void {
    const wrapped = (event: Event) => {
      listener((event as CustomEvent<ConsoleConnectionEvents[K]>).detail);
    };
    this.#events.addEventListener(type, wrapped);
    return () => {
      this.#events.removeEventListener(type, wrapped);
    };
  }

  /** Starts once; construction and importing the package never open a socket. */
  connect(): void {
    if (this.#started || this.#disposed) return;
    this.#started = true;
    this.#setState('connecting');
    void this.#attempt();
  }

  /** Cancels a pending backoff or stopped session and immediately obtains a fresh ticket. */
  retry(): void {
    if (this.#disposed) return;
    this.#started = true;
    this.#invalidate();
    this.#backoff = 250;
    this.#setState('connecting');
    void this.#attempt();
  }

  /** Permanently releases the socket and timers, including an in-flight ticket request. */
  dispose(): void {
    this.#disposed = true;
    this.#invalidate();
    this.#setState('stopped');
  }

  /** UTF-8 keyboard/paste data or already encoded terminal bytes. */
  sendInput(data: string | Uint8Array): boolean {
    if (!this.interactive || this.#socket?.readyState !== 1) return false;
    this.#socket.send(
      typeof data === 'string' ? new TextEncoder().encode(data) : new Uint8Array(data),
    );
    return true;
  }

  /** Sends one changed, valid size on an interactive connection. */
  resize(cols: number, rows: number): boolean {
    if (
      !this.interactive ||
      !Number.isInteger(cols) ||
      !Number.isInteger(rows) ||
      cols < 1 ||
      cols > 1000 ||
      rows < 1 ||
      rows > 1000
    )
      return false;
    const size = `${String(cols)}x${String(rows)}`;
    if (size === this.#size || !this.#send({ t: 'resize', cols, rows })) return false;
    this.#size = size;
    return true;
  }

  /** Read-only viewers may select their own tmux window. */
  selectWindow(name: string): boolean {
    if (!isWindowName(name)) return false;
    if (!this.#send({ t: 'window', name })) return false;
    this.#window = name;
    return true;
  }

  /**
   * Asks the machine for a new shell tab (OS5c-3 D3). Only an interactive connection: the gateway
   * drops it from a read-only one. The machine names the tab; `selected` says which it is.
   */
  openWindow(): boolean {
    return this.interactive && this.#send({ t: 'window_open' });
  }

  /** Asks the machine to close a tab; it refuses `agent` and a running setup itself. */
  closeWindow(name: string): boolean {
    return this.interactive && isWindowName(name) && this.#send({ t: 'window_close', name });
  }

  ping(): boolean {
    return this.#send({ t: 'ping' });
  }

  #emit<K extends keyof ConsoleConnectionEvents>(
    type: K,
    detail: ConsoleConnectionEvents[K],
  ): void {
    this.#events.dispatchEvent(new CustomEvent(type, { detail }));
  }
  #setState(state: ConnectionState): void {
    this.#state = state;
    this.#emit('state', state);
  }
  #setMode(readOnly: boolean): void {
    this.#readOnly = readOnly;
    this.#emit('mode', { t: 'mode', readOnly });
  }

  #send(frame: ClientFrame): boolean {
    if ((this.#state !== 'open' && this.#state !== 'catching_up') || this.#socket?.readyState !== 1)
      return false;
    this.#socket.send(JSON.stringify(frame));
    return true;
  }

  #invalidate(): void {
    this.#generation += 1;
    this.#cancelRetry?.();
    this.#cancelRetry = undefined;
    const socket = this.#socket;
    this.#socket = undefined;
    socket?.close();
    this.#size = undefined;
  }

  async #attempt(): Promise<void> {
    const generation = ++this.#generation;
    try {
      const ticket: ConsoleTicket = await (this.#options.getTicket ?? getConsoleTicket)(
        this.#options.threadKey,
      );
      if (this.#disposed || generation !== this.#generation) return;
      this.#setMode(ticket.mode === 'read-only');
      const url = new URL(ticket.url);
      url.searchParams.set('ticket', ticket.ticket);
      const socket = (
        this.#options.createWebSocket ?? ((address, protocol) => new WebSocket(address, protocol))
      )(url.toString(), CONSOLE_SUBPROTOCOL);
      this.#socket = socket;
      socket.binaryType = 'arraybuffer';
      const current = () =>
        !this.#disposed && this.#socket === socket && generation === this.#generation;
      socket.addEventListener('open', () => {
        if (!current()) return;
        this.#setState('open');
        if (this.#window) this.#send({ t: 'window', name: this.#window });
      });
      socket.addEventListener('message', (event: MessageEvent<unknown>) => {
        if (current()) this.#receive(event.data);
      });
      socket.addEventListener('close', () => {
        if (current()) this.#reconnect();
      });
      socket.addEventListener('error', () => {
        if (current()) this.#reconnect();
      });
    } catch (cause) {
      if (this.#disposed || generation !== this.#generation) return;
      const status =
        typeof cause === 'object' &&
        cause !== null &&
        'status' in cause &&
        typeof cause.status === 'number'
          ? cause.status
          : undefined;
      const code =
        status === 409
          ? 'thread_suspended'
          : status === 403 || status === 404
            ? 'forbidden'
            : 'unavailable';
      const reason = cause instanceof ConsoleTicketError ? cause.reason : undefined;
      this.#emit('error', {
        code,
        cause,
        ...(status === undefined ? {} : { status }),
        ...(reason === undefined ? {} : { reason }),
      });
      if (code === 'unavailable') this.#reconnect();
      else {
        this.#invalidate();
        this.#setState('stopped');
      }
    }
  }

  #receive(data: unknown): void {
    const bytes =
      data instanceof ArrayBuffer
        ? new Uint8Array(data)
        : ArrayBuffer.isView(data)
          ? new Uint8Array(data.buffer, data.byteOffset, data.byteLength)
          : undefined;
    if (bytes) {
      if (bytes.byteLength === 0) return;
      this.#backoff = 250;
      if (this.#state === 'catching_up') this.#setState('open');
      this.#emit('output', bytes);
      return;
    }
    if (typeof data !== 'string') return;
    const frame = parseGatewayFrame(data);
    if (!frame) return;
    switch (frame.t) {
      case 'mode':
        this.#setMode(frame.readOnly);
        break;
      case 'status':
        this.#emit('status', frame);
        break;
      case 'selected':
        this.#window = frame.window;
        this.#emit('selected', frame);
        break;
      case 'exit':
        this.#emit('exit', frame);
        this.#reconnect();
        break;
      case 'error':
        this.#emit('error', { code: frame.code });
        if (frame.code === 'forbidden' || frame.code === 'thread_suspended') {
          this.#invalidate();
          this.#setState('stopped');
        } else this.#reconnect();
        break;
      case 'catching_up':
        this.#setState('catching_up');
        break;
      case 'pong':
        break;
    }
  }

  #reconnect(): void {
    this.#invalidate();
    if (this.#disposed) return;
    this.#setState('reconnecting');
    const delay = this.#backoff;
    this.#backoff = Math.min(delay * 2, 5000);
    const schedule =
      this.#options.schedule ??
      ((callback, ms) => {
        const timer = setTimeout(callback, ms);
        return () => {
          clearTimeout(timer);
        };
      });
    this.#cancelRetry = schedule(() => {
      this.#cancelRetry = undefined;
      void this.#attempt();
    }, delay);
  }
}
