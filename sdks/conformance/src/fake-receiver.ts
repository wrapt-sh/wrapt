/** A local HTTP receiver for SDK and tracker tests: records requests, plays scripted responses. */

import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { gunzipSync } from 'node:zlib';

export interface RecordedRequest {
  method: string;
  path: string;
  headers: Record<string, string | string[] | undefined>;
  rawBody: string;
  /** JSON-decoded body (for `application/json` and `text/plain`); undefined when not JSON. */
  body: unknown;
  receivedAt: number;
}

export interface ScriptedResponse {
  status: number;
  headers?: Record<string, string>;
  setCookie?: string | string[];
  body?: string;
  delayMs?: number;
}

export interface FakeReceiverOptions {
  responses?: ScriptedResponse[];
  defaultResponse?: ScriptedResponse;
}

export interface FakeReceiver {
  /** `http://127.0.0.1:<port>` */
  url: string;
  port: number;
  requests: RecordedRequest[];
  /** Appends scripted responses to the queue. */
  respondWith(responses: ScriptedResponse[]): void;
  /** Resolves with the request list once the predicate holds; rejects on timeout. */
  waitFor(
    predicate: (requests: readonly RecordedRequest[]) => boolean,
    timeoutMs?: number,
  ): Promise<readonly RecordedRequest[]>;
  /** Request handler, for mounting on another server (the browser suite). */
  handle(req: IncomingMessage, res: ServerResponse): void;
  close(): Promise<void>;
}

function decode(raw: string): unknown {
  try {
    return JSON.parse(raw);
  } catch {
    return undefined;
  }
}

export async function startFakeReceiver(opts: FakeReceiverOptions = {}): Promise<FakeReceiver> {
  const queue: ScriptedResponse[] = [...(opts.responses ?? [])];
  const fallback: ScriptedResponse = opts.defaultResponse ?? { status: 200 };
  const requests: RecordedRequest[] = [];
  const waiters = new Set<() => void>();

  const handle = (req: IncomingMessage, res: ServerResponse): void => {
    const chunks: Buffer[] = [];
    req.on('data', (c: Buffer) => chunks.push(c));
    req.on('end', () => {
      let buf: Buffer = Buffer.concat(chunks);
      if (req.headers['content-encoding'] === 'gzip') {
        try {
          buf = gunzipSync(buf);
        } catch {
          // keep the raw bytes
        }
      }
      const rawBody = buf.toString('utf8');
      requests.push({
        method: req.method ?? '',
        path: req.url ?? '',
        headers: { ...req.headers },
        rawBody,
        body: decode(rawBody),
        receivedAt: Date.now(),
      });
      const scripted = queue.shift() ?? fallback;
      const send = (): void => {
        const headers: Record<string, string | string[]> = { ...scripted.headers };
        if (scripted.setCookie !== undefined) headers['set-cookie'] = scripted.setCookie;
        res.writeHead(scripted.status, headers);
        res.end(scripted.body ?? '');
      };
      if (scripted.delayMs) setTimeout(send, scripted.delayMs);
      else send();
      for (const w of [...waiters]) w();
    });
  };

  const server: Server = createServer(handle);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const port = (server.address() as AddressInfo).port;

  return {
    url: `http://127.0.0.1:${port}`,
    port,
    requests,
    respondWith(responses) {
      queue.push(...responses);
    },
    waitFor(predicate, timeoutMs = 5000) {
      return new Promise((resolve, reject) => {
        const check = (): boolean => {
          if (predicate(requests)) {
            cleanup();
            resolve(requests);
            return true;
          }
          return false;
        };
        const timer = setTimeout(() => {
          cleanup();
          reject(
            new Error(
              `waitFor timed out after ${timeoutMs} ms (${requests.length} request(s) seen)`,
            ),
          );
        }, timeoutMs);
        const cleanup = (): void => {
          clearTimeout(timer);
          waiters.delete(check);
        };
        if (!check()) waiters.add(check);
      });
    },
    handle,
    close() {
      return new Promise((resolve) => {
        server.close(() => {
          resolve();
        });
        server.closeAllConnections();
      });
    },
  };
}
