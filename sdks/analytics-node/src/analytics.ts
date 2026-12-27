/**
 * Wrapt server SDK for Node (ADR-0063, D9): an `Analytics` class over `@segment/analytics-node`
 * 3.1.0 with a bounded, non-blocking queue in front of it.
 *
 * Calls build a message with the shared core (`buildMessage`), append it to our ring buffer and
 * return at once. A pump hands messages to the Segment client while fewer than `maxInFlight` are
 * outstanding (tracked with the client's per-call callbacks). Batching, retries, backoff and
 * `Retry-After` are the Segment client's.
 *
 * What is stripped from the Segment client's output (see `normaliseBody`): the client rebuilds each
 * event (adds `integrations`, `_metadata`, empty `traits`/`properties`, its own `context.library`,
 * its own `messageId`) and adds `writeKey` to the body. Those additions are not part of protocol v1,
 * which must match the shared vectors byte for byte. We therefore hand the client a private
 * placeholder `messageId` per event and, in a custom `fetch` handed to its `httpClient` option,
 * swap each event for the exact message we built, and drop `writeKey` (the key travels in the Basic
 * auth header). Retries re-send the same swapped body. Nothing we set is altered.
 *
 * The same `httpClient` splits an oversized batch. The client sizes its batches on the reduced
 * events it was handed (and even then its size count is `encodeURI(json).split(/%..|i/).length`,
 * which counts almost nothing for plain text), so it can pack far more than the protocol's 512 KB
 * batch limit into one request. Handing it the full payload would not fix that, because its
 * accounting is not a byte count. So the swapped body is cut into requests of at most
 * `MAX_SERVER_BATCH_BYTES` (core `splitIntoRequests`) and sent one after another; the first failing
 * response is returned to the client, which then retries the whole batch, and receivers dedupe on
 * `messageId`. Per-message callbacks stay correct because the client still resolves per batch.
 */

import { Analytics as SegmentClient } from '@segment/analytics-node';
import {
  GroupMemory,
  MAX_MESSAGES_PER_REQUEST,
  MAX_MESSAGE_BYTES,
  MAX_SERVER_BATCH_BYTES,
  buildMessage,
  splitIntoRequests,
  byteLength,
  type CallInput,
  type Context,
  type GroupLookup,
  type WraptContext,
  type JsonObject,
  type Message,
  type MessageType,
  type WireConsent,
} from '@wrapt/analytics-core';
import { RingBuffer } from './ring.ts';
import { LIBRARY_NAME, LIBRARY_VERSION } from './version.ts';

const DEFAULT_FLUSH_INTERVAL = 2000;
const DEFAULT_FLUSH_AT = 100;
const DEFAULT_MAX_QUEUE = 10_000;
const MAX_IN_FLIGHT = 1000;
const DEFAULT_MAX_RETRIES = 10;
const DEFAULT_TIMEOUT = 30_000;

export interface AnalyticsLogger {
  debug?(message: string): void;
  warn?(message: string): void;
  error?(message: string): void;
}

export interface AnalyticsOptions {
  writeKey: string;
  /** Base URL of the Wrapt collector. Required: there is no default host. */
  host: string;
  release?: string;
  environment?: string;
  namespace?: string;
  /** Default groups (`{type: key}`) applied to every call. */
  groups?: Record<string, string>;
  /** Milliseconds before a partial batch is sent. Default 2000. */
  flushInterval?: number;
  /** Messages per batch. Default 100. */
  flushAt?: number;
  /** Ring buffer capacity. Default 10,000. */
  maxQueue?: number;
  /** Retries of the Segment client per batch. Default 10. */
  maxRetries?: number;
  /** Capacity of the user to group memory. Default 10,000. */
  groupMemory?: number;
  /** Accept calls but send nothing. */
  disable?: boolean;
  logger?: AnalyticsLogger;
  /** Log to the console when no `logger` is given. */
  debug?: boolean;
}

export interface AnalyticsStats {
  queued: number;
  inFlight: number;
  dropped: number;
  sent: number;
  failed: number;
}

export interface CallParams {
  userId?: string;
  anonymousId?: string;
  context?: Context;
  consent?: Partial<WireConsent>;
  timestamp?: string | Date | number;
  messageId?: string;
}
export interface TrackParams extends CallParams {
  event: string;
  properties?: JsonObject;
}
export interface PageParams extends CallParams {
  name?: string;
  properties?: JsonObject;
}
export interface IdentifyParams extends CallParams {
  traits?: JsonObject;
}
export interface GroupParams extends CallParams {
  groupId: string;
  /** Group type, default `account`. */
  type?: string;
  traits?: JsonObject;
}
export interface AliasParams extends CallParams {
  previousId: string;
}

export interface FlushOptions {
  /** Milliseconds to wait. Default 30,000. */
  timeout?: number;
}

/** The part of `process` used by `installShutdownHooks` (injectable for tests). */
export interface ShutdownProcess {
  on(event: string, listener: () => void): unknown;
  off(event: string, listener: () => void): unknown;
  listenerCount(event: string): number;
  pid?: number;
  kill?(pid: number, signal: string): unknown;
}

interface Pending {
  message: Message;
}

function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export class Analytics {
  readonly config: {
    flushInterval: number;
    flushAt: number;
    maxQueue: number;
    maxInFlight: number;
  };

  readonly #client: SegmentClient;
  readonly #wrapt: WraptContext;
  readonly #defaultGroups: Record<string, string> | undefined;
  readonly #memory: GroupMemory;
  readonly #ring: RingBuffer<Message>;
  readonly #pending = new Map<string, Pending>();
  readonly #logger: AnalyticsLogger;
  #seq = 0;
  #inFlight = 0;
  #dropped = 0;
  #sent = 0;
  #failed = 0;
  #closed = false;
  readonly #deliveryWaiters = new Set<() => void>();
  #flushing: Promise<void> | undefined;
  #shutdown: Promise<void> | undefined;

  constructor(opts: AnalyticsOptions) {
    if (typeof opts.writeKey !== 'string' || opts.writeKey === '') {
      throw new Error('Analytics: writeKey is required');
    }
    if (typeof opts.host !== 'string' || opts.host === '') {
      throw new Error('Analytics: host is required (there is no default host)');
    }
    this.config = {
      flushInterval: opts.flushInterval ?? DEFAULT_FLUSH_INTERVAL,
      flushAt: opts.flushAt ?? DEFAULT_FLUSH_AT,
      maxQueue: opts.maxQueue ?? DEFAULT_MAX_QUEUE,
      maxInFlight: MAX_IN_FLIGHT,
    };
    this.#ring = new RingBuffer<Message>(this.config.maxQueue);
    this.#memory = new GroupMemory(opts.groupMemory ?? 10_000);
    this.#defaultGroups = opts.groups ? { ...opts.groups } : undefined;
    const wrapt: WraptContext = { source: 'server' };
    if (opts.namespace !== undefined) wrapt.namespace = opts.namespace;
    if (opts.release !== undefined) wrapt.release = opts.release;
    if (opts.environment !== undefined) wrapt.environment = opts.environment;
    this.#wrapt = wrapt;
    this.#logger =
      opts.logger ??
      (opts.debug
        ? {
            debug: (m) => {
              console.debug(`[analytics-node] ${m}`);
            },
            warn: (m) => {
              console.warn(`[analytics-node] ${m}`);
            },
            error: (m) => {
              console.error(`[analytics-node] ${m}`);
            },
          }
        : {});

    // The client's URL builder keeps only the origin of `host`, so a path prefix goes into `path`.
    const hostUrl = new URL(opts.host);
    const prefix = hostUrl.pathname.replace(/\/+$/, '');
    this.#client = new SegmentClient({
      writeKey: opts.writeKey,
      host: hostUrl.origin,
      path: `${prefix}/v1/batch`,
      flushInterval: this.config.flushInterval,
      flushAt: this.config.flushAt,
      maxRetries: opts.maxRetries ?? DEFAULT_MAX_RETRIES,
      ...(opts.disable ? { disable: true } : {}),
      httpClient: (url, init) => this.#send(url, init),
    });
    this.#client.on('error', (e) => {
      this.#logger.debug?.(`delivery error: ${String((e as { reason?: unknown }).reason)}`);
    });
  }

  track(p: TrackParams): void {
    this.#call('track', p);
  }
  page(p: PageParams): void {
    this.#call('page', p);
  }
  identify(p: IdentifyParams): void {
    this.#call('identify', p);
  }
  group(p: GroupParams): void {
    this.#call('group', p);
  }
  alias(p: AliasParams): void {
    this.#call('alias', p);
  }

  /**
   * A copy of the remembered groups (`{type: key}`) of an identity, keyed like the memory (user id
   * first, else anonymous id); `{}` when unknown. Lets the flags SDK read the account.
   */
  groupsFor(id: { userId?: string; anonymousId?: string }): Record<string, string> {
    return { ...this.#memory.lookup(id)?.groups };
  }

  stats(): AnalyticsStats {
    return {
      queued: this.#ring.size,
      inFlight: this.#inFlight,
      dropped: this.#dropped,
      sent: this.#sent,
      failed: this.#failed,
    };
  }

  /** Delivers everything queued and in flight, or gives up at the timeout. */
  flush(opts: FlushOptions = {}): Promise<void> {
    this.#flushing ??= this.#flush(opts.timeout ?? DEFAULT_TIMEOUT).finally(() => {
      this.#flushing = undefined;
    });
    return this.#flushing;
  }

  /** Flush, then close the Segment client. Later calls are dropped and counted. Idempotent. */
  shutdown(opts: FlushOptions = {}): Promise<void> {
    this.#shutdown ??= (async () => {
      const timeout = opts.timeout ?? DEFAULT_TIMEOUT;
      const deadline = Date.now() + timeout;
      this.#closed = true;
      await this.flush({ timeout });
      const left = this.#ring.clear();
      if (left > 0) {
        this.#dropped += left;
        this.#logger.warn?.(`shutdown timed out; ${left} queued message(s) dropped`);
      }
      await this.#client.closeAndFlush({ timeout: Math.max(1, deadline - Date.now()) });
    })();
    return this.#shutdown;
  }

  /**
   * Opt-in: flush on SIGTERM, SIGINT and beforeExit. After a signal, when nobody else listens to it,
   * the signal is re-raised so the process still ends. Returns a function that removes the hooks.
   */
  installShutdownHooks(proc: ShutdownProcess = process): () => void {
    const hooks: [string, () => void][] = [];
    const remove = (): void => {
      for (const [ev, fn] of hooks) proc.off(ev, fn);
    };
    for (const sig of ['SIGTERM', 'SIGINT']) {
      const fn = (): void => {
        void this.shutdown().finally(() => {
          remove();
          if (proc.listenerCount(sig) === 0 && proc.kill && proc.pid !== undefined) {
            proc.kill(proc.pid, sig);
          }
        });
      };
      hooks.push([sig, fn]);
    }
    hooks.push([
      'beforeExit',
      () => {
        void this.shutdown();
      },
    ]);
    for (const [ev, fn] of hooks) proc.on(ev, fn);
    return remove;
  }

  #call(type: MessageType, p: CallInput): void {
    const input: CallInput = { ...p };
    const lookup = this.#lookupGroups(input);
    const message = buildMessage(type, input, {
      library: { name: LIBRARY_NAME, version: LIBRARY_VERSION },
      harness: this.#wrapt,
      groups: lookup,
    });
    if (type === 'group' && input.groupId) {
      this.#memory.remember(input, input.type ?? 'account', input.groupId);
    }
    if (this.#closed) {
      this.#dropped++;
      this.#logger.debug?.('call after shutdown dropped');
      return;
    }
    // Snapshot the message as JSON: the caller may reuse or mutate `properties` / `traits` after
    // this returns, and every attempt must send exactly what was size-checked here.
    const json = JSON.stringify(message);
    if (byteLength(json) > MAX_MESSAGE_BYTES) {
      this.#dropped++;
      this.#logger.warn?.(`${type} message above ${MAX_MESSAGE_BYTES} bytes dropped`);
      return;
    }
    const evicted = this.#ring.push(JSON.parse(json) as Message);
    if (evicted) {
      this.#dropped++;
      this.#logger.debug?.('queue full; oldest message dropped');
    }
    this.#pump();
  }

  #lookupGroups(id: CallInput): GroupLookup | undefined {
    const remembered = this.#memory.lookup(id);
    const defaults = this.#defaultGroups;
    if (!defaults) return remembered;
    const out: GroupLookup = { groups: { ...defaults, ...remembered?.groups } };
    const account = remembered?.groupId ?? defaults.account;
    if (account !== undefined) out.groupId = account;
    return out;
  }

  #pump(): void {
    while (this.#inFlight < MAX_IN_FLIGHT) {
      const m = this.#ring.shift();
      if (!m) return;
      this.#hand(m);
    }
  }

  #hand(m: Message): void {
    const id = `hx-pending-${++this.#seq}`;
    this.#pending.set(id, { message: m });
    this.#inFlight++;
    const done = (err?: unknown): void => {
      if (!this.#pending.delete(id)) return;
      this.#inFlight--;
      if (err) {
        this.#failed++;
        this.#logger.error?.(
          `${m.type} message ${m.messageId} not delivered: ${err instanceof Error ? err.message : JSON.stringify(err)}`,
        );
      } else {
        this.#sent++;
      }
      this.#pump();
      for (const w of [...this.#deliveryWaiters]) w();
    };
    const base = {
      messageId: id,
      context: structuredClone(m.context) as never, // the client mutates it (library, _metadata)
      ...(m.userId !== undefined ? { userId: m.userId } : {}),
      ...(m.anonymousId !== undefined ? { anonymousId: m.anonymousId } : {}),
    };
    try {
      switch (m.type) {
        case 'track':
          this.#client.track(
            { ...base, event: m.event as string, properties: m.properties as never } as never,
            done,
          );
          break;
        case 'page':
          this.#client.page(
            { ...base, ...(m.name !== undefined ? { name: m.name } : {}) } as never,
            done,
          );
          break;
        case 'identify':
          this.#client.identify(base as never, done);
          break;
        case 'group':
          this.#client.group({ ...base, groupId: m.groupId as string } as never, done);
          break;
        case 'alias':
          this.#client.alias({ ...base, previousId: m.previousId as string } as never, done);
          break;
      }
    } catch (e) {
      done(e);
    }
  }

  /** Sends the swapped body as one or more requests, each within the batch limit. */
  async #send(
    url: string,
    init: Parameters<typeof fetch>[1] & { body: string },
  ): Promise<Response> {
    const { batch, sentAt } = this.#normaliseBody(init.body);
    const envelopeBytes = byteLength(JSON.stringify({ batch: [], sentAt }));
    const { requests } = splitIntoRequests(batch, {
      maxBytes: MAX_SERVER_BATCH_BYTES,
      maxCount: MAX_MESSAGES_PER_REQUEST,
      envelopeBytes,
    });
    // messages above the per-message limit never get here (dropped in #enqueue), so none are lost
    let last: Response | undefined;
    for (const part of requests.length > 0 ? requests : [batch]) {
      last = await globalThis.fetch(url, {
        ...init,
        body: JSON.stringify({ batch: part, sentAt }),
      });
      if (!last.ok) return last;
    }
    return last as Response;
  }

  /** Replaces each event by the message we built and removes the key from the body (see header). */
  #normaliseBody(body: string): { batch: unknown[]; sentAt: unknown } {
    const parsed = JSON.parse(body) as { batch?: Record<string, unknown>[]; sentAt?: unknown };
    const batch = (parsed.batch ?? []).map((ev) => {
      const entry = this.#pending.get(String(ev.messageId));
      return entry ? entry.message : ev;
    });
    return { batch, sentAt: parsed.sentAt };
  }

  async #flush(timeout: number): Promise<void> {
    const deadline = Date.now() + timeout;
    for (;;) {
      this.#pump();
      if (this.#ring.size === 0 && this.#inFlight === 0) return;
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        this.#logger.warn?.('flush timed out');
        return;
      }
      if (this.#ring.size === 0) {
        // everything is inside the Segment client now, so its flush sees the exact pending count
        await this.#client.flush({ timeout: remaining });
        if (this.#inFlight > 0) await sleep(1);
      } else {
        // the in-flight window is full: wait for deliveries to free it, then hand over more
        await this.#waitForDelivery(remaining);
      }
    }
  }

  #waitForDelivery(ms: number): Promise<void> {
    return new Promise((resolve) => {
      const waiter = (): void => {
        clearTimeout(timer);
        this.#deliveryWaiters.delete(waiter);
        resolve();
      };
      const timer = setTimeout(waiter, ms);
      this.#deliveryWaiters.add(waiter);
    });
  }
}
