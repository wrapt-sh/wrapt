/** Browser queue and transport (D2, D6). */

import {
  MAX_BROWSER_REQUEST_BYTES,
  MAX_MESSAGES_PER_REQUEST,
  backoffDelay,
  byteLength,
  classifyStatus,
  parseRetryAfter,
  splitIntoRequests,
  type Message,
} from '@wrapt/analytics-core';
import type { Env } from './env.ts';

export const FLUSH_INTERVAL_MS = 2000;
export const FLUSH_AT = 10;
export const MAX_ATTEMPTS = 10;
export const STORE_KEY = '_hx_q';
export const STORE_MAX = 100;

export interface Entry {
  _msg: Message;
  /** Serialised once, at the first send; retries resend exactly this. */
  _json?: string;
  _tries: number;
  _at: number;
  _busy: boolean;
  /** Identity epoch for the bootstrap exception (D5). */
  _epoch?: number;
  toJSON(): Message;
}

export function newEntry(msg: Message, bootstrapEpoch?: number): Entry {
  const e: Entry = {
    _msg: msg,
    _tries: 0,
    _at: 0,
    _busy: false,
    toJSON() {
      return this._msg;
    },
  };
  if (bootstrapEpoch !== undefined) e._epoch = bootstrapEpoch;
  return e;
}

export interface SenderOptions {
  _env: Env;
  _key: string;
  _url: string;
  _debug: () => boolean;
  _log: (...a: unknown[]) => void;
  /** Fix the message for sending (bootstrap exception) before it is serialised. */
  _finalise: (e: Entry) => void;
}

export interface Sender {
  _queue: Entry[];
  /** Called after a send settles and removed entries from the queue. */
  _onSettled: () => void;
  _add(e: Entry): void;
  _clear(pred?: (e: Entry) => boolean): void;
  /** Sends everything not in flight now, including entries waiting for a retry. */
  _flush(): Promise<void>;
  /**
   * Unload path: one `sendBeacon` per chunk; when it returns false, `fetch(keepalive)`. Entries
   * handed to a beacon leave the queue; keepalive entries stay until the fetch resolves.
   */
  _beacon(done: () => void): void;
  _destroy(): void;
}

export function createSender(o: SenderOptions): Sender {
  const { _env: env, _log: log } = o;
  let flushTimer: unknown;
  let retryTimer: unknown;
  // destroy is terminal: a request that settles afterwards must not re-arm a timer or send again
  let destroyed = false;
  const idle = (e: Entry): boolean => !e._busy;
  const fetchPost = (body: string, extra?: RequestInit): Promise<Response> =>
    env.fetch(o._url, {
      method: 'POST',
      headers: { 'Content-Type': 'text/plain' },
      body,
      credentials: 'include',
      ...extra,
    });
  const head = (): string =>
    JSON.stringify({ writeKey: o._key, sentAt: new Date(env.now()).toISOString() });

  const remove = (entries: Entry[]): void => {
    s._queue = s._queue.filter((e) => !entries.includes(e));
  };

  const chunks = (entries: Entry[]): Entry[][] => {
    for (const e of entries) {
      if (e._json === undefined) {
        o._finalise(e);
        e._json = JSON.stringify(e._msg);
      }
    }
    const { requests, dropped } = splitIntoRequests(entries, {
      maxBytes: MAX_BROWSER_REQUEST_BYTES,
      maxCount: MAX_MESSAGES_PER_REQUEST,
      envelopeBytes: byteLength(`${head().slice(0, -1)},"batch":[]}`),
    });
    if (dropped.length > 0) {
      log('dropped oversized messages', dropped.length);
      remove(dropped);
    }
    return requests;
  };

  // the batch is composed from the per-message strings serialised once
  const body = (chunk: Entry[]): string =>
    `${head().slice(0, -1)},"batch":[${chunk.map((e) => e._json as string).join(',')}]}`;

  const drain = async (force: boolean): Promise<void> => {
    if (destroyed) return;
    const now = env.now();
    // an automatic drain waits for a scheduled retry (Retry-After, backoff); the retry timer
    // sends everything due, new messages included. Only flush() and the beacon force.
    if (!force && s._queue.some((e) => idle(e) && e._at > now)) return;
    const due = s._queue.filter((e) => idle(e) && (force || e._at <= now));
    if (due.length === 0) return;
    if (flushTimer !== undefined) {
      env.clearTimeout(flushTimer);
      flushTimer = undefined;
    }
    const cs = chunks(due);
    for (const c of cs) for (const e of c) e._busy = true;
    await Promise.all(cs.map(send));
  };

  const armRetry = (): void => {
    if (destroyed) return;
    const waiting = s._queue.filter((e) => idle(e) && e._at > 0).map((e) => e._at);
    if (waiting.length === 0) return;
    if (retryTimer !== undefined) env.clearTimeout(retryTimer);
    retryTimer = env.setTimeout(
      () => {
        retryTimer = undefined;
        void drain(false).then(armRetry);
      },
      // drain() holds everything while ANY idle entry is still waiting, so the release is the
      // latest deadline; the earliest one would re-arm at zero delay until then
      Math.max(0, Math.max(...waiting) - env.now()),
    );
  };

  async function send(chunk: Entry[]): Promise<void> {
    let status: number | 'network' = 'network';
    let retryAfter: number | undefined;
    try {
      const res = await fetchPost(body(chunk));
      status = res.status;
      retryAfter = parseRetryAfter(res.headers.get('Retry-After'), env.now());
    } catch {
      status = 'network';
    }
    const cls = classifyStatus(status);
    log('POST', o._url, status, cls, chunk.length);
    if (cls !== 'retry') {
      if (cls === 'drop') log('dropped (permanent)', status, chunk.length);
      remove(chunk);
      s._onSettled();
      return;
    }
    const survivors: Entry[] = [];
    const exhausted: Entry[] = [];
    for (const e of chunk) {
      e._busy = false;
      e._tries += 1;
      (e._tries >= MAX_ATTEMPTS ? exhausted : survivors).push(e);
    }
    if (exhausted.length > 0) {
      log('dropped after max attempts', exhausted.length);
      remove(exhausted);
    }
    if (survivors.length === 0) return;
    const attempt = Math.max(...survivors.map((e) => e._tries));
    const delay =
      retryAfter ?? backoffDelay(attempt - 1, { baseMs: 1000, capMs: 30000, random: env.random });
    const at = env.now() + delay;
    for (const e of survivors) e._at = at;
    armRetry();
  }

  const s: Sender = {
    _queue: [],
    _onSettled: () => undefined,
    _add(e) {
      s._queue.push(e);
      if (destroyed) return;
      const now = env.now();
      const eligible = (x: Entry): boolean => idle(x) && x._at <= now;
      if (o._debug() || s._queue.filter(eligible).length >= FLUSH_AT) {
        void drain(false);
      } else if (flushTimer === undefined) {
        flushTimer = env.setTimeout(() => {
          flushTimer = undefined;
          void drain(false);
        }, FLUSH_INTERVAL_MS);
      }
    },
    _clear(pred = () => true) {
      s._queue = s._queue.filter((e) => !pred(e));
    },
    _flush: () => drain(true),
    _beacon(done) {
      for (const chunk of chunks(s._queue.filter(idle))) {
        const b = body(chunk);
        if (env.sendBeacon?.(o._url, b) === true) {
          log('beacon', o._url, chunk.length);
          remove(chunk);
          continue;
        }
        for (const e of chunk) e._busy = true;
        const settle = (ok: boolean): void => {
          if (ok) remove(chunk);
          else for (const e of chunk) e._busy = false;
          done();
        };
        try {
          fetchPost(b, { keepalive: true }).then(
            (r) => {
              settle(classifyStatus(r.status) !== 'retry');
            },
            () => {
              settle(false);
            },
          );
        } catch {
          settle(false);
        }
      }
    },
    _destroy() {
      destroyed = true;
      if (flushTimer !== undefined) env.clearTimeout(flushTimer);
      if (retryTimer !== undefined) env.clearTimeout(retryTimer);
      flushTimer = retryTimer = undefined;
    },
  };
  return s;
}
