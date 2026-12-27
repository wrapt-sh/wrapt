/**
 * `RealtimeClient`: the browser end of the ADR-0005 socket (plan 4.2, D12, D14, D24, D26).
 *
 * It owns one WebSocket: subscriptions with reference counts, `hello` batching and resume, one
 * outbound scheduler (at most 15 frames in any rolling second), coverage tracking (a topic is
 * covered once the server has answered a frame sent after its `sub`), reconnect with full-jitter
 * backoff, keepalive, the 30 s `fallback` signal and typed frame listeners. It knows nothing of
 * React or TanStack Query; `attach.ts` and `react.ts` build on it.
 */
import {
  CLOSE_AUTH_ENDED,
  MAX_SUBSCRIPTIONS,
  parseServerFrameResult,
  type ClientFrame,
  type ServerFrame,
  type ServerFrameOf,
  type ServerFrameType,
} from './protocol.ts';
import { SOCKET_OPEN, type WebSocketConstructor, type WebSocketLike } from './socket.ts';
import type { Topic } from './topics.ts';

/** Where the connection is. `idle` is before `connect()`. */
export type ConnectionStatus =
  'idle' | 'connecting' | 'open' | 'reconnecting' | 'fallback' | 'stopped';

/** The connection state `useConnectionState` shows. */
export interface ConnectionState {
  status: ConnectionStatus;
  /** When the socket was last known to be down (or `connect()` was called); `null` while open. */
  downSince: number | null;
}

/** Release data from `welcome` and `system {kind: 'release'}`. */
export interface ReleaseInfo {
  server_version: string;
  min_client_version: string;
}

/** `system {kind: 'maintenance'}` (plan D21). */
export interface MaintenanceInfo {
  read_only: boolean;
  message?: string;
}

/** `system {kind: 'move'}` (OV4f): the instance is being moved to another server. */
export interface MoveInfo {
  state: string;
  moved_to?: string;
}

type TimerHandle = object | number;

/** Minimal event target (`window`, `document`, or a test double). */
export interface EventTargetLike {
  addEventListener(type: string, listener: () => void): void;
  removeEventListener(type: string, listener: () => void): void;
}

export interface RealtimeClientOptions {
  /** `ws://` or `wss://` URL of `/api/v1/ws`. */
  url: string;
  /** `web/<release>`. */
  client: string;
  /** Defaults to the global `WebSocket`. */
  WebSocket?: WebSocketConstructor;
  now?: () => number;
  setTimeout?: (fn: () => void, ms: number) => TimerHandle;
  clearTimeout?: (handle: TimerHandle) => void;
  /** Uniform random in [0, 1); injectable for the backoff. */
  random?: () => number;
  /** The `feed_seq` stored with the persisted cache; sent as `resume` in the first `hello`. */
  resumeFeedSeq?: number;
  /** Close 4401: the session ended. The client stops. */
  onAuthEnded?: () => void;
  onRelease?: (info: ReleaseInfo) => void;
  onMaintenance?: (info: MaintenanceInfo) => void;
  onMove?: (info: MoveInfo) => void;
  /** Every `welcome` after the first. */
  onReconnected?: () => void;
  /** A subscription could not be sent because the 200 cap is reached. Called once per topic. */
  onLimit?: (topic: Topic) => void;
  /** Source of the `online` event (default `window`). */
  onlineTarget?: EventTargetLike;
  /** Source of `visibilitychange` (default `document`). */
  visibilityTarget?: EventTargetLike;
  isVisible?: () => boolean;
}

/**
 * Topics that became covered. `replayed` is true when the `welcome` of a `hello` that carried a
 * resume point confirmed them AND they were covered continuously up to the disconnect (or held
 * before the first `connect()` of a client created with a resume point): the server then replays
 * every matching change since that point, so nothing was missed. Topics whose `sub` was never
 * confirmed before the drop, topics covered by a `sub` batch's pong, and topics of a `hello`
 * without a resume point are not replayed. One welcome may produce two events.
 */
export interface CoveredInfo {
  topics: Topic[];
  replayed: boolean;
}

/** Handler of one frame type; `topics` are the topics of the frame's subscription ids. */
export type FrameHandler<T extends ServerFrameType> = (
  frame: ServerFrameOf<T>,
  topics: Topic[],
) => void;

export interface SubscribeOptions {
  /** Stream offset to replay from (`channel:` topics). */
  from?: number;
}

/** Timing of ADR-0005 and the plan, in milliseconds. */
export const TIMING = {
  unsubLinger: 30_000,
  backoffBase: 500,
  backoffMax: 30_000,
  backoffReset: 10_000,
  ping: 30_000,
  pongTimeout: 10_000,
  fallback: 30_000,
  frameWindow: 1000,
  maxFramesPerWindow: 15,
  coverageTimeout: 500,
} as const;

interface Entry {
  topic: Topic;
  refs: number;
  from: number | undefined;
  id: string | undefined;
  /** The server has (or is about to have) this subscription on the current connection. */
  sent: boolean;
  covered: boolean;
  unsubQueued: boolean;
  /** The server refused or dropped it (any `error` naming it); not re-sent while it stays referenced. */
  blocked: boolean;
  overflow: boolean;
  linger: TimerHandle | undefined;
}

type QueueItem =
  | { k: 'hello' }
  | { k: 'sub'; topic: Topic }
  | { k: 'unsub'; topic: Topic }
  | { k: 'ping'; cover: boolean }
  | { k: 'presence'; location: string; state: string };

interface Waiter {
  topics: Topic[];
  resolve: (covered: boolean) => void;
  timer: TimerHandle;
}

export class RealtimeClient {
  private readonly o: RealtimeClientOptions;
  private readonly entries = new Map<Topic, Entry>();
  private readonly byId = new Map<string, Entry>();
  private readonly handlers = new Map<string, Set<(frame: never, topics: Topic[]) => void>>();
  private readonly stateListeners = new Set<() => void>();
  private readonly coveredListeners = new Set<(info: CoveredInfo) => void>();
  private waiters: Waiter[] = [];

  private state: ConnectionState = { status: 'idle', downSince: null };
  private socket: WebSocketLike | undefined;
  private nextId = 1;
  private everOpened = false;
  private fallbackActive = false;
  private attempt = 0;
  private reconnectHint: number | undefined;
  private welcomes = 0;
  private helloEntries: Entry[] = [];
  private helloResumed = false;
  /**
   * Topics covered continuously up to the last disconnect (or held before the first `connect()`
   * of a client created with a resume point): the server replays what they missed.
   */
  private continuous = new Set<Topic>();
  private connectionOpened = false;
  private connectionWelcomed = false;
  private pingsInFlight: Entry[][] = [];

  private queue: QueueItem[] = [];
  private sentTimes: number[] = [];
  private pumpTimer: TimerHandle | undefined;
  private reconnectTimer: TimerHandle | undefined;
  private fallbackTimer: TimerHandle | undefined;
  private resetTimer: TimerHandle | undefined;
  private pingTimer: TimerHandle | undefined;
  private pongTimer: TimerHandle | undefined;
  private envAttached = false;

  private feedSeqValue: number | undefined;
  private readonly hadResume: boolean;
  private releaseInfo: ReleaseInfo | undefined;
  private malformedCount = 0;

  constructor(options: RealtimeClientOptions) {
    this.o = options;
    this.feedSeqValue = options.resumeFeedSeq;
    this.hadResume = options.resumeFeedSeq !== undefined;
  }

  // ---- clock and timers (injectable) -----------------------------------------------------

  private now(): number {
    return this.o.now ? this.o.now() : Date.now();
  }
  private setTimer(fn: () => void, ms: number): TimerHandle {
    return this.o.setTimeout ? this.o.setTimeout(fn, ms) : globalThis.setTimeout(fn, ms);
  }
  private clearTimer(h: TimerHandle | undefined): void {
    if (h === undefined) return;
    if (this.o.clearTimeout) this.o.clearTimeout(h);
    else globalThis.clearTimeout(h as ReturnType<typeof globalThis.setTimeout>);
  }

  // ---- public state -----------------------------------------------------------------------

  /** The current connection state; the same object until it changes. */
  getState(): ConnectionState {
    return this.state;
  }

  /** Listens for state changes (`useSyncExternalStore`-compatible). Returns the unsubscribe. */
  onState(listener: () => void): () => void {
    this.stateListeners.add(listener);
    return () => {
      this.stateListeners.delete(listener);
    };
  }

  /** The highest `feed_seq` processed (or the resume point), for persistence. */
  get feedSeq(): number | undefined {
    return this.feedSeqValue;
  }

  /** Whether the client was created with a resume point (plan D12). */
  get resumed(): boolean {
    return this.hadResume;
  }

  /** The release data of the latest `welcome` or `system` release frame. */
  get release(): ReleaseInfo | undefined {
    return this.releaseInfo;
  }

  /** How many frames were dropped as malformed. */
  get malformedFrames(): number {
    return this.malformedCount;
  }

  /** The topics that currently have at least one holder. */
  get topics(): Topic[] {
    return [...this.entries.values()].filter((e) => e.refs > 0).map((e) => e.topic);
  }

  private setState(status: ConnectionStatus, downSince: number | null): void {
    if (this.state.status === status && this.state.downSince === downSince) return;
    this.state = { status, downSince };
    for (const l of [...this.stateListeners]) l();
  }

  // ---- connection lifecycle ---------------------------------------------------------------

  /** Opens the socket. Nothing is sent or opened before this is called (plan D12). */
  connect(): void {
    const s = this.state.status;
    if (s !== 'idle' && s !== 'stopped') return;
    this.attempt = 0;
    this.fallbackActive = false;
    if (this.hadResume && s === 'idle') {
      this.continuous = new Set(this.topics);
    }
    this.attachEnv();
    this.markDown();
    this.openSocket();
  }

  /** Closes the socket and stops reconnecting. Subscriptions stay; `connect()` starts again. */
  stop(): void {
    this.detachEnv();
    this.clearAllTimers();
    this.dropSocket(1000);
    this.resetConnectionState();
    this.setState('stopped', null);
  }

  private markDown(): void {
    const at = this.state.downSince ?? this.now();
    this.setState(this.statusWhileDown(), at);
    if (this.fallbackTimer === undefined && !this.fallbackActive) {
      this.fallbackTimer = this.setTimer(() => {
        this.fallbackTimer = undefined;
        if (this.state.status === 'open' || this.state.status === 'stopped') return;
        this.fallbackActive = true;
        this.setState('fallback', this.state.downSince);
      }, TIMING.fallback);
    }
  }

  private statusWhileDown(): ConnectionStatus {
    if (this.fallbackActive) return 'fallback';
    return this.everOpened ? 'reconnecting' : 'connecting';
  }

  private openSocket(): void {
    this.clearTimer(this.reconnectTimer);
    this.reconnectTimer = undefined;
    const Ctor = this.o.WebSocket ?? globalThis.WebSocket;
    let socket: WebSocketLike;
    try {
      socket = new Ctor(this.o.url);
    } catch {
      this.scheduleReconnect();
      return;
    }
    this.socket = socket;
    socket.onopen = () => {
      if (this.socket === socket) this.handleOpen();
    };
    socket.onmessage = (ev: { data: unknown }) => {
      if (this.socket === socket && typeof ev.data === 'string') this.handleMessage(ev.data);
    };
    socket.onclose = (ev: { code: number }) => {
      if (this.socket === socket) this.handleClose(ev.code);
    };
    socket.onerror = () => {
      /* the close event follows */
    };
  }

  private handleOpen(): void {
    this.everOpened = true;
    this.fallbackActive = false;
    this.clearTimer(this.fallbackTimer);
    this.fallbackTimer = undefined;
    this.resetConnectionState();
    this.connectionOpened = true;
    this.connectionWelcomed = false;
    this.setState('open', null);
    this.clearTimer(this.resetTimer);
    this.resetTimer = this.setTimer(() => {
      this.resetTimer = undefined;
      this.attempt = 0;
    }, TIMING.backoffReset);
    this.queue.push({ k: 'hello' });
    this.armKeepalive();
    this.pump();
  }

  private handleClose(code: number): void {
    this.socket = undefined;
    this.afterSocketGone(code);
  }

  /** Detaches and closes the current socket without waiting for its close event. */
  private dropSocket(code: number): void {
    const s = this.socket;
    if (!s) return;
    this.socket = undefined;
    s.onopen = s.onmessage = s.onclose = s.onerror = null;
    try {
      s.close(code);
    } catch {
      /* already closed */
    }
  }

  private afterSocketGone(code: number): void {
    this.clearTimer(this.resetTimer);
    this.resetTimer = undefined;
    this.clearTimer(this.pingTimer);
    this.clearTimer(this.pongTimer);
    this.pingTimer = this.pongTimer = undefined;
    this.clearTimer(this.pumpTimer);
    this.pumpTimer = undefined;
    if (this.connectionOpened && this.connectionWelcomed) {
      this.continuous = new Set(
        [...this.entries.values()].filter((e) => e.refs > 0 && e.covered).map((e) => e.topic),
      );
    }
    this.connectionOpened = false;
    this.connectionWelcomed = false;
    this.resetConnectionState();
    if (this.state.status === 'stopped') return;
    if (code === CLOSE_AUTH_ENDED) {
      this.detachEnv();
      this.clearAllTimers();
      this.setState('stopped', null);
      this.o.onAuthEnded?.();
      return;
    }
    this.markDown();
    this.scheduleReconnect();
  }

  private scheduleReconnect(): void {
    this.clearTimer(this.reconnectTimer);
    let delay: number;
    if (this.reconnectHint !== undefined) {
      delay = this.reconnectHint;
      this.reconnectHint = undefined;
    } else {
      const cap = Math.min(TIMING.backoffMax, TIMING.backoffBase * 2 ** this.attempt);
      delay = (this.o.random ? this.o.random() : Math.random()) * cap;
      this.attempt += 1;
    }
    this.reconnectTimer = this.setTimer(() => {
      this.reconnectTimer = undefined;
      this.openSocket();
    }, delay);
  }

  /** `online` and `visibilitychange` to visible: reconnect now when the socket is down. */
  private reconnectNow(): void {
    const s = this.state.status;
    if (s === 'open' || s === 'idle' || s === 'stopped' || this.socket !== undefined) return;
    this.attempt = 0;
    this.openSocket();
  }

  private attachEnv(): void {
    if (this.envAttached) return;
    this.envAttached = true;
    this.onlineTarget()?.addEventListener('online', this.onOnline);
    this.visibilityTarget()?.addEventListener('visibilitychange', this.onVisibility);
  }

  private detachEnv(): void {
    if (!this.envAttached) return;
    this.envAttached = false;
    this.onlineTarget()?.removeEventListener('online', this.onOnline);
    this.visibilityTarget()?.removeEventListener('visibilitychange', this.onVisibility);
  }

  private onlineTarget(): EventTargetLike | undefined {
    return this.o.onlineTarget ?? (typeof window === 'undefined' ? undefined : window);
  }
  private visibilityTarget(): EventTargetLike | undefined {
    return this.o.visibilityTarget ?? (typeof document === 'undefined' ? undefined : document);
  }
  private readonly onOnline = (): void => {
    this.reconnectNow();
  };
  private readonly onVisibility = (): void => {
    const visible = this.o.isVisible ? this.o.isVisible() : document.visibilityState === 'visible';
    if (visible) this.reconnectNow();
  };

  private clearAllTimers(): void {
    for (const k of [
      'pumpTimer',
      'reconnectTimer',
      'fallbackTimer',
      'resetTimer',
      'pingTimer',
      'pongTimer',
    ] as const) {
      this.clearTimer(this[k]);
      this[k] = undefined;
    }
  }

  /** Per-connection state goes back to "nothing sent": ids, coverage, the queue, the window. */
  private resetConnectionState(): void {
    this.queue = [];
    this.sentTimes = [];
    this.nextId = 1;
    this.byId.clear();
    this.helloEntries = [];
    this.pingsInFlight = [];
    for (const e of [...this.entries.values()]) {
      if (e.refs === 0) {
        this.clearTimer(e.linger);
        this.entries.delete(e.topic);
        continue;
      }
      e.sent = false;
      e.covered = false;
      e.id = undefined;
      e.unsubQueued = false;
      e.overflow = false;
    }
  }

  // ---- subscriptions ----------------------------------------------------------------------

  /**
   * Subscribes to `topic`; the first holder sends `sub` (or puts it in the next `hello`). The
   * returned function releases this holder; the `unsub` goes out 30 s after the last holder left.
   */
  subscribe(topic: Topic, options: SubscribeOptions = {}): () => void {
    let e = this.entries.get(topic);
    if (!e) {
      e = {
        topic,
        refs: 0,
        from: options.from,
        id: undefined,
        sent: false,
        covered: false,
        unsubQueued: false,
        blocked: false,
        overflow: false,
        linger: undefined,
      };
      this.entries.set(topic, e);
    }
    e.refs += 1;
    if (e.refs === 1) this.activate(e);
    let released = false;
    return () => {
      if (released) return;
      released = true;
      this.releaseTopic(topic);
    };
  }

  /** A subscription without a query: `user:me` for the session, restored queries' topics. */
  hold(topic: Topic, options: SubscribeOptions = {}): () => void {
    return this.subscribe(topic, options);
  }

  /** Records the stream offset to resume from if the topic is re-subscribed (`channel:` topics). */
  setResumeOffset(topic: Topic, offset: number): void {
    const e = this.entries.get(topic);
    if (e) e.from = offset;
  }

  private isSocketOpen(): boolean {
    return this.state.status === 'open' && this.socket?.readyState === SOCKET_OPEN;
  }

  private activate(e: Entry): void {
    this.clearTimer(e.linger);
    e.linger = undefined;
    if (e.unsubQueued) {
      this.removeQueued((q) => q.k === 'unsub' && q.topic === e.topic);
      e.unsubQueued = false;
      return;
    }
    if (e.sent || e.blocked) return;
    if (this.isSocketOpen()) this.requestSub(e);
  }

  private releaseTopic(topic: Topic): void {
    const e = this.entries.get(topic);
    if (!e || e.refs === 0) return;
    e.refs -= 1;
    if (e.refs > 0) return;
    if (!e.sent) {
      this.removeQueued((q) => q.k === 'sub' && q.topic === topic);
      this.entries.delete(topic);
      return;
    }
    e.linger = this.setTimer(() => {
      e.linger = undefined;
      if (e.refs > 0 || !e.sent) return;
      if (this.isSocketOpen()) {
        e.unsubQueued = true;
        this.queue.push({ k: 'unsub', topic });
        this.pump();
      } else {
        this.entries.delete(topic);
      }
    }, TIMING.unsubLinger);
  }

  private reserved(): number {
    let n = 0;
    for (const e of this.entries.values()) if (e.sent) n += 1;
    return n + this.queue.filter((q) => q.k === 'sub').length;
  }

  private requestSub(e: Entry): void {
    if (this.reserved() >= MAX_SUBSCRIPTIONS) {
      if (!e.overflow) {
        e.overflow = true;
        this.o.onLimit?.(e.topic);
      }
      return;
    }
    e.overflow = false;
    this.queue.push({ k: 'sub', topic: e.topic });
    this.ensureCoverPing();
    this.pump();
  }

  private drainOverflow(): void {
    if (!this.isSocketOpen()) return;
    for (const e of this.entries.values()) {
      if (!e.overflow || e.refs === 0 || e.sent || e.blocked) continue;
      if (this.reserved() >= MAX_SUBSCRIPTIONS) return;
      e.overflow = false;
      this.queue.push({ k: 'sub', topic: e.topic });
      this.ensureCoverPing();
    }
    this.pump();
  }

  /** Whether `topic` is subscribed on the server and the server has answered after it. */
  isCovered(topic: Topic): boolean {
    return this.isSocketOpen() && this.entries.get(topic)?.covered === true;
  }

  /**
   * Resolves `true` once every topic is covered, `false` after `timeoutMs` (default 500 ms) or at
   * once when the socket is not open (plan D12 and the fallback apply then). Topics nobody holds,
   * dropped by the server or beyond the cap are not waited for.
   */
  whenCovered(topics: Topic[], options: { timeoutMs?: number } = {}): Promise<boolean> {
    if (!this.isSocketOpen()) return Promise.resolve(false);
    if (this.allCovered(topics)) return Promise.resolve(true);
    return new Promise<boolean>((resolve) => {
      const waiter: Waiter = {
        topics,
        resolve,
        timer: this.setTimer(() => {
          this.waiters = this.waiters.filter((w) => w !== waiter);
          resolve(false);
        }, options.timeoutMs ?? TIMING.coverageTimeout),
      };
      this.waiters.push(waiter);
    });
  }

  /** Listens for topics becoming covered (after a pong or a welcome). */
  onCovered(listener: (info: CoveredInfo) => void): () => void {
    this.coveredListeners.add(listener);
    return () => {
      this.coveredListeners.delete(listener);
    };
  }

  private allCovered(topics: Topic[]): boolean {
    return topics.every((t) => {
      const e = this.entries.get(t);
      return !e || e.refs === 0 || e.blocked || e.overflow || e.covered;
    });
  }

  /** Resolves every pending `whenCovered` whose topics are now all covered or not waited for. */
  private settleWaiters(): void {
    const done = this.waiters.filter((w) => this.allCovered(w.topics));
    if (done.length === 0) return;
    this.waiters = this.waiters.filter((w) => !done.includes(w));
    for (const w of done) {
      this.clearTimer(w.timer);
      w.resolve(true);
    }
  }

  private markCovered(list: Entry[], isReplayed: (e: Entry) => boolean): void {
    const fresh = list.filter((e) => this.entries.get(e.topic) === e && e.sent && !e.covered);
    if (fresh.length === 0) return;
    for (const e of fresh) e.covered = true;
    this.settleWaiters();
    for (const replayed of [false, true]) {
      const topics = fresh.filter((e) => isReplayed(e) === replayed).map((e) => e.topic);
      if (topics.length === 0) continue;
      for (const l of [...this.coveredListeners]) l({ topics, replayed });
    }
  }

  // ---- frame listeners --------------------------------------------------------------------

  /** Listens for frames of type `t`. Frames of unknown subscriptions never reach it. */
  onFrame<T extends ServerFrameType>(t: T, handler: FrameHandler<T>): () => void {
    let set = this.handlers.get(t);
    if (!set) this.handlers.set(t, (set = new Set()));
    const h = handler as (frame: never, topics: Topic[]) => void;
    set.add(h);
    return () => {
      set.delete(h);
    };
  }

  private emit(frame: ServerFrame, topics: Topic[]): void {
    for (const h of [...(this.handlers.get(frame.t) ?? [])]) h(frame as never, topics);
  }

  /** Sends the user's presence (ADR-0005), through the scheduler. Dropped while not open. */
  sendPresence(location: string, state: string): void {
    if (!this.isSocketOpen()) return;
    this.removeQueued((q) => q.k === 'presence' && q.location === location);
    this.queue.push({ k: 'presence', location, state });
    this.pump();
  }

  // ---- inbound ----------------------------------------------------------------------------

  private topicsOf(ids: string[]): Topic[] {
    const out: Topic[] = [];
    for (const id of ids) {
      const e = this.byId.get(id);
      if (e) out.push(e.topic);
    }
    return out;
  }

  private handleMessage(text: string): void {
    const r = parseServerFrameResult(text);
    if (!r.ok) {
      if (r.reason === 'malformed') this.malformedCount += 1;
      return;
    }
    // Any frame proves the connection is alive.
    this.clearTimer(this.pongTimer);
    this.pongTimer = undefined;
    const f = r.frame;
    switch (f.t) {
      case 'welcome':
        this.handleWelcome(f);
        this.emit(f, []);
        return;
      case 'pong': {
        const batch = this.pingsInFlight.shift();
        if (batch) this.markCovered(batch, () => false);
        this.emit(f, []);
        return;
      }
      case 'change': {
        const topics = this.topicsOf(f.subs);
        if (topics.length === 0) return;
        if (this.feedSeqValue === undefined || f.feed_seq > this.feedSeqValue)
          this.feedSeqValue = f.feed_seq;
        this.emit(f, topics);
        return;
      }
      case 'notify':
      case 'chunk':
      case 'gap': {
        const topics = this.topicsOf([f.sub]);
        if (topics.length > 0) this.emit(f, topics);
        return;
      }
      case 'error': {
        if (f.sub === undefined) {
          this.emit(f, []);
          return;
        }
        const e = this.byId.get(f.sub);
        if (!e) return;
        // Every error that names a subscription means the server did not register it (ADR-0005
        // notes, KR8 D10): drop it for any code, so it is never reported as covered.
        this.dropByServer(e);
        this.emit(f, [e.topic]);
        return;
      }
      case 'resync': {
        if (f.subs === undefined) {
          this.emit(f, []);
          return;
        }
        const topics = this.topicsOf(f.subs);
        if (topics.length > 0) this.emit(f, topics);
        return;
      }
      case 'system':
        if (f.kind === 'release') {
          this.releaseInfo = {
            server_version: f.server_version,
            min_client_version: f.min_client_version,
          };
          this.o.onRelease?.(this.releaseInfo);
        } else if (f.kind === 'move') {
          this.o.onMove?.({
            state: f.state,
            ...(f.moved_to === undefined ? {} : { moved_to: f.moved_to }),
          });
        } else {
          this.o.onMaintenance?.({
            read_only: f.read_only,
            ...(f.message === undefined ? {} : { message: f.message }),
          });
        }
        this.emit(f, []);
        return;
      case 'reconnect':
        this.reconnectHint = f.after_ms;
        this.emit(f, []);
        this.dropSocket(1000);
        this.afterSocketGone(1000);
        return;
      case 'presence':
        this.emit(f, []);
        return;
    }
  }

  private handleWelcome(f: ServerFrameOf<'welcome'>): void {
    this.welcomes += 1;
    if (this.feedSeqValue === undefined) this.feedSeqValue = f.feed_seq;
    this.releaseInfo = {
      server_version: f.server_version,
      min_client_version: f.min_client_version,
    };
    const batch = this.helloEntries;
    this.helloEntries = [];
    const resumed = this.helloResumed;
    this.helloResumed = false;
    this.connectionWelcomed = true;
    this.markCovered(batch, (e) => resumed && this.continuous.has(e.topic));
    this.o.onRelease?.(this.releaseInfo);
    if (this.welcomes > 1) this.o.onReconnected?.();
  }

  private dropByServer(e: Entry): void {
    if (e.id !== undefined) this.byId.delete(e.id);
    e.id = undefined;
    e.sent = false;
    e.covered = false;
    e.blocked = true;
    this.drainOverflow();
    // A waiter that only waited for dropped topics must not sit until its timeout.
    this.settleWaiters();
  }

  // ---- outbound scheduler (plan D24) ------------------------------------------------------

  private removeQueued(pred: (q: QueueItem) => boolean): void {
    this.queue = this.queue.filter((q) => !pred(q));
  }

  private ensureCoverPing(): void {
    this.removeQueued((q) => q.k === 'ping' && q.cover);
    this.queue.push({ k: 'ping', cover: true });
  }

  /** Some sent topic is not covered and no ping in flight will cover it. */
  private hasUncoveredWithoutPing(): boolean {
    const inFlight = new Set(this.pingsInFlight.flat());
    for (const e of this.entries.values()) {
      if (e.sent && !e.covered && !inFlight.has(e)) return true;
    }
    return false;
  }

  private pump(): void {
    if (!this.isSocketOpen()) return;
    for (;;) {
      const item = this.queue[0];
      if (!item) return;
      const t = this.now();
      this.sentTimes = this.sentTimes.filter((s) => t - s < TIMING.frameWindow);
      const oldest = this.sentTimes[0];
      if (this.sentTimes.length >= TIMING.maxFramesPerWindow && oldest !== undefined) {
        if (this.pumpTimer === undefined) {
          this.pumpTimer = this.setTimer(
            () => {
              this.pumpTimer = undefined;
              this.pump();
            },
            Math.max(0, oldest + TIMING.frameWindow - t),
          );
        }
        return;
      }
      // The last slot of a window goes to a cover ping while a sent topic has none in flight, so
      // a queued topic is covered one round trip after the window it was sent in.
      if (
        item.k !== 'ping' &&
        this.sentTimes.length === TIMING.maxFramesPerWindow - 1 &&
        this.hasUncoveredWithoutPing()
      ) {
        this.queue.unshift({ k: 'ping', cover: true });
        continue;
      }
      this.queue.shift();
      const frame = this.buildFrame(item);
      if (frame === undefined) continue;
      this.sentTimes.push(t);
      this.transmit(frame, item);
    }
  }

  /** Turns a queue item into a frame, or `undefined` when it no longer applies. */
  private buildFrame(item: QueueItem): ClientFrame | undefined {
    switch (item.k) {
      case 'hello': {
        const subs: { id: string; topic: string; from?: number }[] = [];
        const included: Entry[] = [];
        for (const e of this.entries.values()) {
          if (e.refs === 0 || e.blocked) continue;
          if (subs.length >= MAX_SUBSCRIPTIONS) {
            if (!e.overflow) {
              e.overflow = true;
              this.o.onLimit?.(e.topic);
            }
            continue;
          }
          e.id = `s${String(this.nextId++)}`;
          e.sent = true;
          e.covered = false;
          this.byId.set(e.id, e);
          included.push(e);
          subs.push({
            id: e.id,
            topic: e.topic,
            ...(e.from === undefined ? {} : { from: e.from }),
          });
        }
        this.helloEntries = included;
        this.helloResumed = this.feedSeqValue !== undefined;
        return {
          t: 'hello',
          client: this.o.client,
          ...(this.feedSeqValue === undefined ? {} : { resume: { feed_seq: this.feedSeqValue } }),
          subs,
        };
      }
      case 'sub': {
        const e = this.entries.get(item.topic);
        if (!e || e.refs === 0 || e.sent || e.blocked) return undefined;
        e.id = `s${String(this.nextId++)}`;
        e.sent = true;
        e.covered = false;
        e.overflow = false;
        this.byId.set(e.id, e);
        return {
          t: 'sub',
          id: e.id,
          topic: e.topic,
          ...(e.from === undefined ? {} : { from: e.from }),
        };
      }
      case 'unsub': {
        const e = this.entries.get(item.topic);
        if (!e || !e.unsubQueued || e.id === undefined) return undefined;
        const id = e.id;
        this.byId.delete(id);
        this.entries.delete(item.topic);
        e.sent = false;
        return { t: 'unsub', id };
      }
      case 'ping': {
        const pending = [...this.entries.values()].filter((e) => e.sent && !e.covered);
        if (item.cover && pending.length === 0) return undefined;
        this.pingsInFlight.push(pending);
        return { t: 'ping' };
      }
      case 'presence':
        return { t: 'presence', location: item.location, state: item.state };
    }
  }

  private transmit(frame: ClientFrame, item: QueueItem): void {
    try {
      this.socket?.send(JSON.stringify(frame));
    } catch {
      return;
    }
    if (item.k === 'unsub') this.drainOverflow();
    if (item.k === 'ping' && !item.cover) this.startPongTimer();
  }

  // ---- keepalive --------------------------------------------------------------------------

  private armKeepalive(): void {
    this.clearTimer(this.pingTimer);
    this.pingTimer = this.setTimer(() => {
      this.pingTimer = undefined;
      this.removeQueued((q) => q.k === 'ping' && !q.cover);
      this.queue.unshift({ k: 'ping', cover: false });
      this.pump();
      this.armKeepalive();
    }, TIMING.ping);
  }

  private startPongTimer(): void {
    if (this.pongTimer !== undefined) return;
    this.pongTimer = this.setTimer(() => {
      this.pongTimer = undefined;
      // The connection is dead: reconnect without waiting for a close handshake.
      this.dropSocket(4000);
      this.afterSocketGone(4000);
    }, TIMING.pongTimeout);
  }
}
