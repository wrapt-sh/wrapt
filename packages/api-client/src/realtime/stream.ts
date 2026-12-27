/**
 * Stream buffers (ADR-0005 `chunk` and `gap`): a store per topic that keeps chunks ordered and
 * de-duplicated by `offset`, repairs a `gap` through the subscriber's `fetchRange`, and resumes
 * from the highest offset after a reconnect. It has no React dependency; `react.ts` wraps it in
 * `useStream`.
 */
import { TIMING, type RealtimeClient } from './client.ts';
import type { Topic } from './topics.ts';

/** One stream entry. */
export interface StreamChunk<T = unknown> {
  offset: number;
  data: T;
}

/**
 * `connecting`: the socket is not open; `catching-up`: a gap is being fetched; `error`: a repair
 * failed; `forbidden`: access to the stream was revoked (`error forbidden` or `resync
 * acl_changed`): the buffer is empty and stays so until the subscription is started again.
 */
export type StreamStatus = 'connecting' | 'live' | 'catching-up' | 'error' | 'forbidden';

export interface StreamSnapshot<T = unknown> {
  /** Ordered by offset, no duplicates. */
  chunks: readonly StreamChunk<T>[];
  status: StreamStatus;
}

export interface StreamOptions<T = unknown> {
  /** Offset to replay from (`sub.from`). */
  from?: number;
  /** Fetches the chunks of `[from, to]` over REST after a `gap`. */
  fetchRange?: (from: number, to: number) => Promise<readonly StreamChunk<T>[]>;
}

/**
 * A buffer subscribed to one topic while it has listeners. When the last listener leaves, the
 * topic is released at once (the client keeps it for its own 30 s linger) and the buffer, with
 * the frame handlers that feed it, stays for the same 30 s: a listener that returns within it
 * finds the history; after it the buffer is dropped. `sharedStream` hands one store per topic to
 * every consumer.
 */
export class StreamStore<T = unknown> {
  private readonly client: RealtimeClient;
  private readonly topic: Topic;
  private options: StreamOptions<T>;
  private readonly byOffset = new Map<number, StreamChunk<T>>();
  /** The chunks in arrival order; sorted by offset before a snapshot when `unsorted` is set. */
  private ordered: StreamChunk<T>[] = [];
  private unsorted = false;
  /** The highest and the lowest offset held (no spread over the keys: it throws on big maps). */
  private topOffset: number | undefined;
  private lowOffset: number | undefined;
  private readonly listeners = new Set<() => void>();
  private cleanup: (() => void) | undefined;
  private release: (() => void) | undefined;
  private lingerTimer: ReturnType<typeof globalThis.setTimeout> | undefined;
  private onDispose: (() => void) | undefined;
  private catchingUp = 0;
  private failed = false;
  private forbidden = false;
  /** The lowest `from` already requested by `requestFrom`, so a re-render does not ask again. */
  private lowestRequested: number | undefined;
  /** Bumped by a revocation; a repair that started before it is ignored when it settles. */
  private generation = 0;
  private snapshot: StreamSnapshot<T>;

  constructor(client: RealtimeClient, topic: Topic, options: StreamOptions<T> = {}) {
    this.client = client;
    this.topic = topic;
    this.options = options;
    this.snapshot = { chunks: [], status: this.status() };
  }

  /** Replaces the options (the latest `fetchRange` is always used). */
  setOptions(options: StreamOptions<T>): void {
    this.options = options;
  }

  /** The current snapshot; the same object until something changes. */
  getSnapshot = (): StreamSnapshot<T> => this.snapshot;

  /** Listens for changes. The first listener subscribes the topic, the last one releases it. */
  subscribe = (listener: () => void): (() => void) => {
    this.listeners.add(listener);
    if (this.listeners.size === 1) this.start();
    return () => {
      this.listeners.delete(listener);
      if (this.listeners.size === 0) this.stop();
    };
  };

  /** Adds chunks (live or fetched); duplicates of an offset are ignored. */
  add(chunks: readonly StreamChunk<T>[]): void {
    if (this.forbidden) return;
    let changed = false;
    for (const c of chunks) {
      if (this.byOffset.has(c.offset)) continue;
      this.byOffset.set(c.offset, c);
      if (this.topOffset === undefined || c.offset > this.topOffset) this.topOffset = c.offset;
      else this.unsorted = true;
      if (this.lowOffset === undefined || c.offset < this.lowOffset) this.lowOffset = c.offset;
      this.ordered.push(c);
      changed = true;
    }
    if (changed && this.topOffset !== undefined) {
      this.client.setResumeOffset(this.topic, this.topOffset);
    }
    this.publish(changed);
  }

  private status(): StreamStatus {
    if (this.forbidden) return 'forbidden';
    if (this.failed) return 'error';
    if (this.catchingUp > 0) return 'catching-up';
    return this.client.getState().status === 'open' ? 'live' : 'connecting';
  }

  private publish(chunksChanged: boolean): void {
    const status = this.status();
    if (!chunksChanged && status === this.snapshot.status) return;
    if (chunksChanged && this.unsorted) {
      this.ordered.sort((a, b) => a.offset - b.offset);
      this.unsorted = false;
    }
    const chunks = chunksChanged ? [...this.ordered] : this.snapshot.chunks;
    this.snapshot = { chunks, status };
    for (const l of [...this.listeners]) l();
  }

  private start(): void {
    if (this.cleanup !== undefined) {
      // Back within the linger: keep the buffer and take the topic again.
      globalThis.clearTimeout(this.lingerTimer);
      this.lingerTimer = undefined;
      this.release = this.client.subscribe(this.topic, this.resumeOptions());
      this.publish(false);
      return;
    }
    this.release = this.client.subscribe(this.topic, this.resumeOptions());
    const offChunk = this.client.onFrame('chunk', (f, topics) => {
      if (topics.includes(this.topic)) this.add([{ offset: f.offset, data: f.data as T }]);
    });
    const offGap = this.client.onFrame('gap', (f, topics) => {
      if (topics.includes(this.topic)) void this.repair(f.from, f.to);
    });
    const offState = this.client.onState(() => {
      this.publish(false);
    });
    const offError = this.client.onFrame('error', (f, topics) => {
      if (f.code === 'forbidden' && topics.includes(this.topic)) this.revoke();
    });
    // `resync acl_changed` naming this stream, or naming nothing (all subscriptions), revokes.
    // Any other `resync` that names it (or nothing) means the replay cannot be resumed: repair
    // from the next offset to the end of the stream through `fetchRange`, keeping the buffer.
    const offResync = this.client.onFrame('resync', (f, topics) => {
      if (f.subs !== undefined && !topics.includes(this.topic)) return;
      if (f.reason === 'acl_changed') this.revoke();
      else void this.repair(this.nextOffset(), Number.MAX_SAFE_INTEGER);
    });
    this.cleanup = () => {
      offChunk();
      offGap();
      offError();
      offResync();
      offState();
    };
    this.publish(false);
  }

  private resumeOptions(): { from?: number } {
    if (this.topOffset !== undefined) return { from: this.topOffset };
    return this.options.from === undefined ? {} : { from: this.options.from };
  }

  /** The topic goes back at once; the buffer lingers, then (or at once if revoked) it is dropped. */
  private stop(): void {
    this.release?.();
    this.release = undefined;
    if (this.forbidden) {
      this.teardown();
      return;
    }
    this.lingerTimer = globalThis.setTimeout(() => {
      this.lingerTimer = undefined;
      this.teardown();
    }, TIMING.unsubLinger);
  }

  private teardown(): void {
    this.cleanup?.();
    this.cleanup = undefined;
    this.clearBuffer();
    this.generation += 1;
    this.catchingUp = 0;
    this.failed = false;
    this.forbidden = false;
    this.lowestRequested = undefined;
    this.snapshot = { chunks: [], status: this.status() };
    this.onDispose?.();
  }

  /**
   * A later consumer asks for history from `from`. If the buffer starts after it, the missing
   * range `[from, first - 1]` is requested through the consumer's `fetchRange` (a consumer
   * without one gets what the buffer has).
   */
  requestFrom(from: number | undefined): void {
    if (from === undefined || this.forbidden) return;
    const first = this.lowOffset ?? this.options.from;
    if (first === undefined || first <= from) return;
    if (this.lowestRequested !== undefined && this.lowestRequested <= from) return;
    this.lowestRequested = from;
    void this.repair(from, first - 1);
  }

  /** @internal called by the registry. */
  setDisposer(fn: () => void): void {
    this.onDispose = fn;
  }

  private nextOffset(): number {
    const base = (this.options.from ?? 1) - 1;
    return Math.max(base, this.topOffset ?? base) + 1;
  }

  /** Access was revoked: forget the content, invalidate outstanding repairs, report no access. */
  private revoke(): void {
    const had = this.byOffset.size > 0;
    this.clearBuffer();
    this.generation += 1;
    this.catchingUp = 0;
    this.failed = false;
    this.forbidden = true;
    this.publish(had);
  }

  private clearBuffer(): void {
    this.byOffset.clear();
    this.ordered = [];
    this.unsorted = false;
    this.topOffset = undefined;
    this.lowOffset = undefined;
  }

  private async repair(from: number, to: number): Promise<void> {
    const fetchRange = this.options.fetchRange;
    if (!fetchRange) return;
    if (this.forbidden) return;
    const generation = this.generation;
    this.catchingUp += 1;
    this.failed = false;
    this.publish(false);
    try {
      const chunks = await fetchRange(from, to);
      if (generation !== this.generation) return; // revoked meanwhile; the counters were reset
      this.catchingUp -= 1;
      this.add(chunks);
    } catch {
      if (generation !== this.generation) return;
      this.catchingUp -= 1;
      this.failed = true;
      this.publish(false);
    }
  }
}

const registries = new WeakMap<RealtimeClient, Map<Topic, StreamStore<never>>>();

/**
 * The one buffer of `topic` for `client`, shared by every consumer for the subscription's
 * lifetime including the 30 s linger. Options only apply to the consumer that creates the
 * store; a later consumer with an earlier `from` triggers `requestFrom`.
 */
export function sharedStream<T = unknown>(
  client: RealtimeClient,
  topic: Topic,
  options: StreamOptions<T> = {},
): StreamStore<T> {
  let byTopic = registries.get(client);
  if (!byTopic) {
    byTopic = new Map();
    registries.set(client, byTopic);
  }
  const existing = byTopic.get(topic);
  if (existing) return existing;
  const store = new StreamStore<T>(client, topic, options);
  const map = byTopic;
  store.setDisposer(() => {
    if (map.get(topic) === (store as unknown as StreamStore<never>)) map.delete(topic);
  });
  map.set(topic, store as unknown as StreamStore<never>);
  return store;
}
