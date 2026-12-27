/** A local fake of the flags CDN and the signed policy endpoint, for the flags SDK tests. */

import { createHash } from 'node:crypto';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';

export interface FlagsRequest {
  method: string;
  /** Path with query string, as received. */
  path: string;
  headers: Record<string, string | string[] | undefined>;
}

export interface ScriptedFlagsResponse {
  status: number;
  body?: string | object;
  headers?: Record<string, string>;
  delayMs?: number;
}

export interface FakeFlagsOptions {
  /** Allow a browser page on another origin to fetch (`Access-Control-Allow-Origin: *`, exposes `ETag`). */
  cors?: boolean;
}

export interface FakeFlagsServer {
  /** `http://127.0.0.1:<port>` */
  url: string;
  /** `${url}/flags/v1` */
  flagsHost: string;
  requests: FlagsRequest[];
  /** Publishes a payload: it becomes the latest object and is kept as an immutable version. */
  setPayload(
    clientKey: string,
    payload: { payload_version: string } & Record<string, unknown>,
  ): void;
  /** Queues scripted responses for an exact path (without query); they win over the stored objects. */
  script(path: string, responses: ScriptedFlagsResponse[]): void;
  /** The JWS served at `GET /_hx/policy`, or undefined for 404. */
  setPolicy(jws: string | undefined): void;
  close(): Promise<void>;
}

const LATEST_CC = 'max-age=30, stale-while-revalidate=300, stale-if-error=86400';
const IMMUTABLE_CC = 'public, max-age=31536000, immutable';

function etagOf(body: string): string {
  return `"${createHash('sha256').update(body).digest('hex').slice(0, 32)}"`;
}

export async function startFakeFlagsServer(opts: FakeFlagsOptions = {}): Promise<FakeFlagsServer> {
  const latest = new Map<string, string>();
  const versions = new Map<string, string>(); // `${clientKey}/${version}` -> body
  const scripts = new Map<string, ScriptedFlagsResponse[]>();
  const requests: FlagsRequest[] = [];
  let policy: string | undefined;

  const cors: Record<string, string> = opts.cors
    ? {
        'Access-Control-Allow-Origin': '*',
        'Access-Control-Expose-Headers': 'ETag',
        'Access-Control-Allow-Headers': 'If-None-Match, Cache-Control, Content-Type',
        'Access-Control-Allow-Methods': 'GET, OPTIONS',
      }
    : {};

  const send = (
    res: ServerResponse,
    status: number,
    headers: Record<string, string>,
    body?: string,
  ): void => {
    res.writeHead(status, { ...cors, ...headers });
    res.end(body);
  };

  const handle = (req: IncomingMessage, res: ServerResponse): void => {
    const path = req.url ?? '';
    requests.push({ method: req.method ?? '', path, headers: { ...req.headers } });
    const bare = path.split('?')[0] ?? '';

    if (req.method === 'OPTIONS') {
      send(res, 204, {});
      return;
    }

    const queue = scripts.get(bare);
    const scripted = queue?.shift();
    if (scripted) {
      const body =
        scripted.body === undefined
          ? undefined
          : typeof scripted.body === 'string'
            ? scripted.body
            : JSON.stringify(scripted.body);
      const go = (): void => {
        send(
          res,
          scripted.status,
          { 'Content-Type': 'application/json', ...scripted.headers },
          body,
        );
      };
      if (scripted.delayMs) setTimeout(go, scripted.delayMs);
      else go();
      return;
    }

    if (req.method !== 'GET') {
      send(res, 405, {});
      return;
    }

    if (bare === '/_hx/policy') {
      if (policy === undefined) send(res, 404, {});
      else
        send(
          res,
          200,
          { 'Content-Type': 'application/jose', 'Cache-Control': 'max-age=60' },
          policy,
        );
      return;
    }

    let body: string | undefined;
    let cacheControl = LATEST_CC;
    const m = /^\/flags\/v1\/([^/]+?)\.json$/.exec(bare);
    const v = /^\/flags\/v1\/([^/]+)\/([^/]+)\.json$/.exec(bare);
    if (m?.[1]) body = latest.get(m[1]);
    else if (v?.[1] && v[2]) {
      body = versions.get(`${v[1]}/${v[2]}`);
      cacheControl = IMMUTABLE_CC;
    }
    if (body === undefined) {
      send(res, 404, { 'Content-Type': 'application/json' }, '{"error":"not found"}');
      return;
    }
    const etag = etagOf(body);
    const headers = { ETag: etag, 'Cache-Control': cacheControl };
    if (req.headers['if-none-match'] === etag) {
      send(res, 304, headers);
      return;
    }
    send(res, 200, { ...headers, 'Content-Type': 'application/json' }, body);
  };

  const server = createServer(handle);
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;

  return {
    url,
    flagsHost: `${url}/flags/v1`,
    requests,
    setPayload(clientKey, payload) {
      if (typeof payload.payload_version !== 'string')
        throw new Error('payload_version must be a string');
      const body = JSON.stringify(payload);
      latest.set(clientKey, body);
      versions.set(`${clientKey}/${payload.payload_version}`, body);
    },
    script(path, responses) {
      scripts.set(path, [...(scripts.get(path) ?? []), ...responses]);
    },
    setPolicy(jws) {
      policy = jws;
    },
    close() {
      return new Promise<void>((resolve) => {
        server.closeAllConnections();
        server.close(() => {
          resolve();
        });
      });
    },
  };
}
