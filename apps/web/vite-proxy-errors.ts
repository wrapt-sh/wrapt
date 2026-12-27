import { appendFileSync } from 'node:fs';
import type { IncomingMessage, ClientRequest } from 'node:http';
import type { Socket } from 'node:net';

/**
 * Tells a WebSocket reset at browser teardown (a spec ends and closes its contexts) from a real
 * proxy error, for the e2e run (dev/e2e.sh, scripts/e2e-proxy-check.ts, ADR-0025). Only the e2e
 * run attaches it (WRAPT_E2E_PROXY_RECORD); development behaves as before.
 */

export interface WsObservations {
  /** The backend answered 101 to the upgrade. */
  upgraded: boolean;
  /** Every error seen on the connection, on either leg. */
  errors: { leg: 'backend' | 'browser'; code?: string }[];
  /** The browser leg emitted 'end' (FIN) while Vite's write side to the browser was still open. */
  browserEndedWhileWritable: boolean;
}

export interface WsVerdict {
  verdict: 'teardown' | 'error';
  reason: string;
}

const RESET_CODES = new Set(['ECONNRESET', 'EPIPE']);

/**
 * A teardown reset needs all of: the upgrade succeeded; every error is ECONNRESET or EPIPE; and the
 * browser closed the connection itself (an ECONNRESET/EPIPE on its leg, or its FIN before Vite ended).
 */
export function judgeWsConnection(o: WsObservations): WsVerdict {
  if (!o.upgraded) return { verdict: 'error', reason: 'error before the upgrade completed' };
  const other = o.errors.find((e) => !e.code || !RESET_CODES.has(e.code));
  if (other)
    return {
      verdict: 'error',
      reason: `error code ${other.code ?? 'unknown'} on the ${other.leg} leg`,
    };
  if (o.errors.length === 0) return { verdict: 'error', reason: 'no error observed' };
  const browserAborted = o.errors.some((e) => e.leg === 'browser') || o.browserEndedWhileWritable;
  if (!browserAborted)
    return {
      verdict: 'error',
      reason: 'the backend reset a connection the browser still had open',
    };
  return {
    verdict: 'teardown',
    reason: 'the browser closed the connection and the backend leg was reset',
  };
}

interface ErrorEntry {
  leg: 'backend' | 'browser';
  code?: string;
  message: string;
  at: string;
}

interface ConnState {
  url: string;
  upgraded: boolean;
  errors: ErrorEntry[];
  flushed: number;
  browserEndedWhileWritable: boolean;
  browserClosedFirst: boolean;
  closed: boolean;
}

interface ProxyLike {
  on(event: string, listener: (...args: never[]) => void): unknown;
}

function codeOf(err: unknown): string | undefined {
  const code = (err as { code?: unknown } | null)?.code;
  return typeof code === 'string' ? code : undefined;
}

/**
 * Returns a Vite proxy `configure` function. It records the same two WebSocket errors Vite logs
 * ("ws proxy error:" for the backend leg, "ws proxy socket error:" for the browser leg), one JSON
 * line per connection that had an error, appended when the browser socket closes. No payload,
 * header or cookie is recorded.
 */
export function wsProxyRecorder(file: string): (proxy: ProxyLike, options: unknown) => void {
  return (proxy) => {
    const states = new WeakMap<Socket, ConnState>();

    const stateOf = (socket: Socket, url = ''): ConnState => {
      let s = states.get(socket);
      if (!s) {
        s = {
          url,
          upgraded: false,
          errors: [],
          flushed: 0,
          browserEndedWhileWritable: false,
          browserClosedFirst: false,
          closed: false,
        };
        states.set(socket, s);
      }
      return s;
    };

    const flush = (s: ConnState) => {
      if (s.errors.length === 0 || s.flushed === s.errors.length) return;
      const { verdict, reason } = judgeWsConnection({
        upgraded: s.upgraded,
        errors: s.errors,
        browserEndedWhileWritable: s.browserEndedWhileWritable,
      });
      const record = {
        at: new Date().toISOString(),
        url: s.url,
        upgraded: s.upgraded,
        errors: s.errors.slice(s.flushed),
        browserClosedFirst: s.browserClosedFirst,
        verdict,
        reason,
      };
      s.flushed = s.errors.length;
      appendFileSync(file, `${JSON.stringify(record)}\n`);
    };

    const add = (s: ConnState, leg: 'backend' | 'browser', err: unknown) => {
      const code = codeOf(err);
      s.errors.push({
        leg,
        ...(code ? { code } : {}),
        message: err instanceof Error ? err.message : String(err),
        at: new Date().toISOString(),
      });
      // An error after the browser socket closed has no later 'close' to write it.
      if (s.closed) flush(s);
    };

    proxy.on('proxyReqWs', (proxyReq: ClientRequest, req: IncomingMessage, socket: Socket) => {
      const s = stateOf(socket, req.url ?? '');
      s.url = req.url ?? s.url;
      proxyReq.once('upgrade', () => {
        s.upgraded = true;
      });
      // prependListener: the 'end' handling in net/http must not end our side before we look.
      socket.prependListener('end', () => {
        if (!socket.writableEnded) {
          s.browserEndedWhileWritable = true;
          if (s.errors.length === 0) s.browserClosedFirst = true;
        }
      });
      socket.on('error', (err) => {
        if (s.errors.length === 0) s.browserClosedFirst = true;
        add(s, 'browser', err);
      });
      socket.once('close', () => {
        s.closed = true;
        flush(s);
      });
    });

    // Vite logs "ws proxy error:" for this event when the third argument is a socket, not a response.
    proxy.on('error', (err: unknown, _req: unknown, res: unknown) => {
      if (res === null || typeof res !== 'object' || 'req' in res) return;
      add(stateOf(res as Socket), 'backend', err);
    });
  };
}
