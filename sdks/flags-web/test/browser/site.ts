/**
 * The test site of the flags browser matrix: one Node HTTP server per test that
 *  - renders pages with `@wrapt/flags-node`'s `visitor()` and its unmodified `bootstrapScript()`,
 *  - serves the built tracker (`analytics-web/dist/s.js`) and flags module (`dist/x.js`, `sx.js`,
 *    `dist/esm/index.js`),
 *  - receives the tracker's events on `/_hx/e` and, like DT3's edge, issues `_hx_id` on the first
 *    request that carries an allowed event and no cookie.
 * The flags CDN, the signed policy endpoint and the server SDK's own analytics receiver are separate
 * local servers (the CDN is cross-origin, as in production). A site lives for one test.
 */
import { existsSync, readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import {
  generatePolicyKey,
  signPolicy,
  startFakeFlagsServer,
  startFakeReceiver,
  type FakeFlagsServer,
  type FakeReceiver,
  type RecordedRequest,
} from '@wrapt/analytics-conformance';
import { uuidv7, type Message } from '@wrapt/analytics-core';
import { Analytics } from '@wrapt/analytics-node';
import { FlagsEngine } from '@wrapt/flags-core';
import { Flags, type Visitor } from '@wrapt/flags-node';

const here = fileURLToPath(new URL('.', import.meta.url));
const flagsDist = join(here, '..', '..', 'dist');
const trackerDist = join(here, '..', '..', '..', 'analytics-web', 'dist');

export const CLIENT_KEY = 'sdk-web-example';
export const EXP_ID = '018f2b6c-1111-7000-8000-000000000001';

export function rule(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    key: 'AB-1',
    seed: '0123456789abcdef',
    hashVersion: 2,
    hashAttribute: 'visitor_id',
    variations: [false, true],
    weights: [0.5, 0.5],
    coverage: 1,
    meta: [{ key: 'A' }, { key: 'B' }],
    ...over,
  };
}

export function payload(
  over: { version?: string; rules?: Record<string, unknown>[] } = {},
): { payload_version: string } & Record<string, unknown> {
  return {
    format: 1,
    client_key: CLIENT_KEY,
    kind: 'browser',
    payload_version: over.version ?? '17',
    features: { 'new-checkout': { defaultValue: false, rules: over.rules ?? [rule()] } },
    experiments: { 'AB-1': { id: EXP_ID, unit_type: 'visitor', phase: 2 } },
  };
}

/** A kill switch: a force rule ahead of the experiment (ADR-0071 section 5). */
export function killSwitch(version: string): ReturnType<typeof payload> {
  return payload({ version, rules: [{ force: false }, rule()] });
}

/** A UUIDv7-shaped id that the payload assigns to `variant` (the server reuses a valid `_hx_id`). */
export function idIn(variant: 'A' | 'B', from = 0): string {
  const engine = new FlagsEngine({ sdk: 't', sdkVersion: '0', onExposure: () => undefined });
  engine.setPayload(payload());
  for (let i = from; i < from + 2000; i++) {
    const id = `018f2b6c-0000-7000-8000-${String(i).padStart(12, '0')}`;
    const v = engine
      .scope({ ids: { visitorId: id }, tracking: false, source: 'server' })
      .getVariant('AB-1');
    if (v === variant) return id;
  }
  throw new Error('no id for ' + variant);
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

function readDist(dir: string, file: string): string {
  const path = join(dir, file);
  if (!existsSync(path)) {
    throw new Error(
      `${path} is missing: run "pnpm --filter @wrapt/analytics-web build && pnpm --filter @wrapt/flags-web build" first.`,
    );
  }
  return readFileSync(path, 'utf8');
}

export function batchOf(req: RecordedRequest): Message[] {
  const body = req.body as { batch?: Message[] } | undefined;
  return Array.isArray(body?.batch) ? body.batch : [];
}

export interface SiteOptions {
  /** `prod`/`production` turns the `X-Hx-Force` header off. Default `staging`. */
  environment?: string;
  /** Script a 500 for the server's first payload fetch (the browser's own fetches succeed). */
  failServerFetch?: boolean;
  /** Publish the payload on the fake CDN before the server SDK starts. Default true. */
  publish?: boolean;
}

export type Render = (visitor: Visitor, req: IncomingMessage) => string | Promise<string>;

export class Site {
  readonly cdn: FakeFlagsServer;
  /** The tracker's events (`/_hx/e`). */
  readonly receiver: FakeReceiver;
  /** The server SDK's analytics: a server render must never put an exposure here. */
  readonly serverReceiver: FakeReceiver;
  readonly flags: Flags;
  readonly port: number;
  /** `Set-Cookie` header values of the page responses, in order. */
  readonly pageCookies: string[][] = [];
  /** Cookies the receiver issued, in order. */
  readonly issued: string[] = [];
  readonly #renders = new Map<string, Render>();
  readonly #server: Server;
  readonly #analytics: Analytics;

  private constructor(
    cdn: FakeFlagsServer,
    receiver: FakeReceiver,
    serverReceiver: FakeReceiver,
    flags: Flags,
    analytics: Analytics,
    server: Server,
    port: number,
  ) {
    this.cdn = cdn;
    this.receiver = receiver;
    this.serverReceiver = serverReceiver;
    this.flags = flags;
    this.#analytics = analytics;
    this.#server = server;
    this.port = port;
  }

  static async start(opts: SiteOptions = {}): Promise<Site> {
    readDist(flagsDist, 'x.js');
    readDist(trackerDist, 's.js');
    const cdn = await startFakeFlagsServer({ cors: true });
    const receiver = await startFakeReceiver({ defaultResponse: { status: 202 } });
    const serverReceiver = await startFakeReceiver({ defaultResponse: { status: 202 } });

    const key = generatePolicyKey();
    const now = Math.floor(Date.now() / 1000);
    cdn.setPolicy(
      signPolicy(
        {
          version: 1,
          issued_at: now,
          expires_at: now + 86_400,
          default_mode: 'full',
          modes: { DE: 'consent_required', FR: 'exempt_measurement', US: 'full' },
          consent_cookie: '_hx_consent',
        },
        { kid: 'k1', privateKey: key.privateKey },
      ),
    );
    if (opts.publish !== false) cdn.setPayload(CLIENT_KEY, payload());
    if (opts.failServerFetch) cdn.script(`/flags/v1/${CLIENT_KEY}.json`, [{ status: 500 }]);

    const analytics = new Analytics({
      writeKey: 'wk_test_example',
      host: serverReceiver.url,
      flushInterval: 20,
      maxRetries: 1,
    });
    const flags = new Flags({
      clientKey: CLIENT_KEY,
      flagsHost: cdn.flagsHost,
      analytics,
      pollIntervalMs: 0,
      apiHost: cdn.url,
      policyKeys: { k1: key.publicKey },
      secureCookies: false,
      environment: opts.environment ?? 'staging',
    });
    await flags.ready();

    const ref: { site?: Site } = {};
    const server = createServer((req, res) => {
      void ref.site?.route(req, res);
    });
    await new Promise<void>((resolve) => server.listen(0, resolve));
    const port = (server.address() as AddressInfo).port;
    ref.site = new Site(cdn, receiver, serverReceiver, flags, analytics, server, port);
    return ref.site;
  }

  origin(host = 'localhost'): string {
    return `http://${host}:${String(this.port)}`;
  }

  /** Renders `path` per request with the server SDK's visitor helper. */
  page(path: string, render: Render): void {
    this.#renders.set(path, render);
  }

  /** Serves static HTML at `path` (no server SDK involved). */
  staticPage(path: string, html: string): void {
    this.#renders.set(path, () => html);
  }

  messages(): Message[] {
    return this.receiver.requests.flatMap(batchOf);
  }

  /** The `experiment_exposure` events the tracker received, in order. */
  exposures(): Message[] {
    return this.messages().filter((m) => m.event === 'experiment_exposure');
  }

  async waitForMessage(predicate: (m: Message) => boolean, timeoutMs = 10_000): Promise<Message> {
    await this.receiver.waitFor((reqs) => reqs.some((r) => batchOf(r).some(predicate)), timeoutMs);
    return this.messages().find(predicate) as Message;
  }

  async close(): Promise<void> {
    this.flags.close();
    await this.#analytics.shutdown({ timeout: 1000 });
    await new Promise<void>((resolve) => {
      this.#server.close(() => {
        resolve();
      });
      this.#server.closeAllConnections();
    });
    await this.receiver.close();
    await this.serverReceiver.close();
    await this.cdn.close();
  }

  async route(req: IncomingMessage, res: ServerResponse): Promise<void> {
    const url = req.url ?? '/';
    const pathname = new URL(url, 'http://x.example').pathname;
    try {
      if (pathname === '/_hx/e') {
        this.#receive(req, res);
        return;
      }
      const js: Record<string, [string, string]> = {
        '/_hx/s.js': [trackerDist, 's.js'],
        '/_hx/x.js': [flagsDist, 'x.js'],
        '/_hx/sx.js': [flagsDist, 'sx.js'],
        '/esm/index.js': [flagsDist, 'esm/index.js'],
      };
      const file = js[pathname];
      if (file) {
        res.writeHead(200, {
          'Content-Type': 'application/javascript; charset=utf-8',
          'Cache-Control': 'no-store',
        });
        res.end(readDist(file[0], file[1]));
        return;
      }
      if (pathname === '/favicon.ico') {
        res.writeHead(204).end();
        return;
      }
      const render = this.#renders.get(pathname);
      if (!render) {
        res.writeHead(404, { 'Content-Type': 'text/plain' }).end('not found');
        return;
      }
      const visitor = await this.flags.visitor(req);
      const html = await render(visitor, req);
      const headers: Record<string, string | string[]> = {
        'Content-Type': 'text/html; charset=utf-8',
        'Cache-Control': 'no-store',
      };
      if (visitor.setCookie.length > 0) headers['Set-Cookie'] = visitor.setCookie;
      this.pageCookies.push(visitor.setCookie);
      res.writeHead(200, headers);
      res.end(html);
    } catch (e) {
      res.writeHead(500, { 'Content-Type': 'text/plain' }).end(String(e));
    }
  }

  /** The receiver, plus the edge's `Set-Cookie` rule (DT3 contract). */
  #receive(req: IncomingMessage, res: ServerResponse): void {
    const writeHead = res.writeHead.bind(res) as (s: number, h?: object) => ServerResponse;
    res.writeHead = ((status: number, headers: Record<string, string | string[]> = {}) => {
      const last = this.receiver.requests.at(-1);
      const cookies = last ? this.#cookiesFor(last) : undefined;
      if (cookies) headers['set-cookie'] = cookies;
      return writeHead(status, headers);
    }) as ServerResponse['writeHead'];
    this.receiver.handle(req, res);
  }

  #cookiesFor(req: RecordedRequest): string[] | undefined {
    if (/(?:^|;\s*)_hx_id=/.test(String(req.headers.cookie ?? ''))) return undefined;
    const allowed = batchOf(req).filter((m) => {
      if (m.context.harness?.evidence === true) return false;
      const a = m.context.consent?.analytics;
      return a === 'granted' || a === 'not_required';
    });
    if (allowed.length === 0) return undefined;
    const given = allowed.find((m) => m.anonymousId && UUID.test(m.anonymousId))?.anonymousId;
    const id = given ?? uuidv7();
    const cookies = [`_hx_id=${id}; Path=/; SameSite=Lax; Max-Age=3600`];
    this.issued.push(id);
    return cookies;
  }
}

export interface ShellOptions {
  /** The tracker's policy prefix (`self.__hxp`); the edge adds it to `s.js` in production. */
  policy?: { mode: 'consent_required' | 'exempt_measurement' | 'full'; version: number } | null;
  /** Inline script in `<head>` before the loaders (for example `self.__hxf={poll_interval_ms:300}`). */
  pre?: string;
  /** A server `bootstrapScript()` (unmodified) goes here. */
  bootstrap?: string;
  /** `s`: tracker only (`x.js` is injected by `init({flags:true})`); `sx`: tracker plus flags. */
  loader?: 's' | 'sx';
  /** `hx.init` options. */
  init?: Record<string, unknown>;
  /** Extra `<head>` markup after the init script (the one-line template call goes here). */
  head?: string;
  body?: string;
}

/** A page shell: policy prefix, bootstrap, loader, `hx.init`. */
export function shell(o: ShellOptions = {}): string {
  const policy = o.policy === undefined ? { mode: 'full', version: 1 } : o.policy;
  const loader = o.loader ?? 's';
  const init = {
    key: 'pk_test_example',
    apiHost: '/_hx',
    autocapture: false,
    forms: false,
    ...(loader === 's' ? { flags: true } : {}),
    ...o.init,
  };
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Test page</title>
${policy ? `<script>self.__hxp=${JSON.stringify(policy)};</script>` : ''}
${o.pre ? `<script>${o.pre}</script>` : ''}
${o.bootstrap ?? ''}
<script src="/_hx/${loader === 'sx' ? 'sx' : 's'}.js"></script>
<script>hx.init(${JSON.stringify(init)});</script>
${o.head ?? ''}
</head><body>
${o.body ?? '<h1>Test page</h1>'}
</body></html>`;
}

/** The one-line template call that works before `x.js` has loaded (README). */
export const queueTrack = (key: string): string =>
  `<script>(self.hxfq=self.hxfq||[]).push(['track',${JSON.stringify(key)}]);</script>`;
