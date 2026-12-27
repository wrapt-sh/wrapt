/**
 * The test site of the browser matrix: one Node HTTP server that serves per-test pages, the built
 * tracker (`dist/`) and a fake receiver on `/_hx/e`. The receiver mimics DT3's edge: it issues
 * `Set-Cookie: _hx_id=<uuidv7>` on the first request that carries an allowed event and no `_hx_id`
 * cookie (the tracker itself never writes that cookie, ADR-0063/0068).
 *
 * A site lives for one test (see `fixtures.ts`): Firefox delivers a closed page's `sendBeacon`
 * after the context has closed, so a shared site would receive the previous test's late beacon.
 */
import { existsSync, readFileSync } from 'node:fs';
import { createServer, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { uuidv7, type Message } from '@wrapt/analytics-core';
import {
  startFakeReceiver,
  type FakeReceiver,
  type RecordedRequest,
} from '@wrapt/analytics-conformance';

const root = join(fileURLToPath(new URL('.', import.meta.url)), '..', '..');
const dist = join(root, 'dist');

export interface SitePolicy {
  mode: 'consent_required' | 'exempt_measurement' | 'full';
  version: number;
}

/** Everything a test changes about the site. */
export interface SiteConfig {
  policy: SitePolicy | null;
  /** `Max-Age` of the issued `_hx_id`, in seconds. */
  maxAge: number;
}

export interface Issued {
  /** The full Set-Cookie header values sent in one response. */
  headers: string[];
  id: string;
}

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

function readDist(file: string): string {
  const path = join(dist, file);
  if (!existsSync(path)) {
    throw new Error(
      `${path} is missing: run "pnpm --filter @wrapt/analytics-web build" before the browser tests.`,
    );
  }
  return readFileSync(path, 'utf8');
}

export function batchOf(req: RecordedRequest): Message[] {
  const body = req.body as { batch?: Message[] } | undefined;
  return Array.isArray(body?.batch) ? body.batch : [];
}

export class Site {
  readonly receiver: FakeReceiver;
  readonly port: number;
  config: SiteConfig = { policy: null, maxAge: 3600 };
  /** Cookies the receiver issued, in order. */
  issued: Issued[] = [];
  /** Hits per tracker file (`s.js`, `a.js`, `f.js`). */
  hits: Record<string, number> = {};
  readonly #pages = new Map<string, string>();
  readonly #server: Server;

  private constructor(receiver: FakeReceiver, server: Server, port: number) {
    this.receiver = receiver;
    this.#server = server;
    this.port = port;
  }

  static async start(): Promise<Site> {
    readDist('s.js'); // fail early and clearly when the build is missing
    const receiver = await startFakeReceiver({ defaultResponse: { status: 202 } });
    const ref: { site?: Site } = {};
    const server = createServer((req, res) => {
      ref.site?.route(req.url ?? '/', req, res);
    });
    await new Promise<void>((resolve) => server.listen(0, resolve));
    const port = (server.address() as AddressInfo).port;
    ref.site = new Site(receiver, server, port);
    return ref.site;
  }

  /** `http://localhost:<port>` or another host name of this machine. */
  origin(host = 'localhost'): string {
    return `http://${host}:${this.port}`;
  }

  /** Serves `html` at `path` (a pathname, no query). */
  page(path: string, html: string): void {
    this.#pages.set(path, html);
  }

  /** All decoded messages the receiver got, in order. */
  messages(): Message[] {
    return this.receiver.requests.flatMap(batchOf);
  }

  /** Waits until some message satisfies `predicate`. */
  async waitForMessage(predicate: (m: Message) => boolean, timeoutMs = 10_000): Promise<Message> {
    await this.receiver.waitFor((reqs) => reqs.some((r) => batchOf(r).some(predicate)), timeoutMs);
    return this.messages().find(predicate) as Message;
  }

  /** Waits until at least `n` messages satisfy `predicate`. */
  async waitForCount(
    n: number,
    predicate: (m: Message) => boolean,
    timeoutMs = 10_000,
  ): Promise<Message[]> {
    await this.receiver.waitFor(
      (reqs) => reqs.flatMap(batchOf).filter(predicate).length >= n,
      timeoutMs,
    );
    return this.messages().filter(predicate);
  }

  async close(): Promise<void> {
    await new Promise<void>((resolve) => {
      this.#server.close(() => {
        resolve();
      });
      this.#server.closeAllConnections();
    });
    await this.receiver.close();
  }

  route(
    url: string,
    req: Parameters<FakeReceiver['handle']>[0],
    res: Parameters<FakeReceiver['handle']>[1],
  ): void {
    const pathname = new URL(url, 'http://x.example').pathname;
    if (pathname === '/_hx/e') {
      this.#receive(req, res);
      return;
    }
    const js = /^\/_hx\/([saf])\.js$/.exec(pathname);
    if (js) {
      const file = `${js[1] as string}.js`;
      this.hits[file] = (this.hits[file] ?? 0) + 1;
      const prefix =
        file === 's.js' && this.config.policy
          ? `self.__hxp=${JSON.stringify(this.config.policy)};`
          : '';
      res.writeHead(200, {
        'Content-Type': 'application/javascript; charset=utf-8',
        'Cache-Control': 'no-store',
      });
      res.end(prefix + readDist(file));
      return;
    }
    if (pathname === '/favicon.ico') {
      res.writeHead(204).end();
      return;
    }
    const html = this.#pages.get(pathname);
    if (html === undefined) {
      res.writeHead(404, { 'Content-Type': 'text/plain' }).end('not found');
      return;
    }
    res.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store' });
    res.end(html);
  }

  /** The receiver, plus the edge's `Set-Cookie` rule (DT3 contract). */
  #receive(req: Parameters<FakeReceiver['handle']>[0], res: ServerResponse): void {
    const writeHead = res.writeHead.bind(res) as (
      status: number,
      headers?: object,
    ) => ServerResponse;
    res.writeHead = ((status: number, headers: Record<string, string | string[]> = {}) => {
      const last = this.receiver.requests.at(-1);
      const cookies = last ? this.#cookiesFor(last) : undefined;
      if (cookies) headers['set-cookie'] = cookies.headers;
      return writeHead(status, headers);
    }) as ServerResponse['writeHead'];
    this.receiver.handle(req, res);
  }

  #cookiesFor(req: RecordedRequest): Issued | undefined {
    const cookieHeader = String(req.headers.cookie ?? '');
    if (/(?:^|;\s*)_hx_id=/.test(cookieHeader)) return undefined;
    const allowed = batchOf(req).filter((m) => {
      if (m.context.harness?.evidence === true) return false; // consent records never issue IDs
      if (m.context.consent?.basis === 'form') return false; // a form grant is not device consent
      const a = m.context.consent?.analytics;
      return a === 'granted' || a === 'not_required';
    });
    if (allowed.length === 0) return undefined;
    // DT3: a linker-adopted ID in the body becomes the cookie; otherwise a new UUIDv7.
    const given = allowed.find((m) => m.anonymousId && UUID.test(m.anonymousId))?.anonymousId;
    const id = given ?? uuidv7();
    const headers = [
      `_hx_id=${id}; Path=/; SameSite=Lax; Max-Age=${this.config.maxAge}`,
      `_hx_sid=${uuidv7()}; Path=/; SameSite=Lax`,
    ];
    const issued = { headers, id };
    this.issued.push(issued);
    return issued;
  }
}

export interface PageOptions {
  /** `hx.init` options (JSON); `null` loads `s.js` without calling `init`. */
  init?: Record<string, unknown> | null;
  head?: string;
  body?: string;
  /** Extra inline script run after init. */
  script?: string;
}

/** A test page: the tracker script, `hx.init(...)` and `window.__hxModulesReady`. */
export function pageHtml(o: PageOptions = {}): string {
  const init = o.init === null ? undefined : { key: 'pk_test_example', ...o.init };
  const initScript =
    init === undefined
      ? ''
      : `<script>
hx.init(${JSON.stringify(init)});
window.__hxModulesReady = Promise.all(
  Array.prototype.map.call(document.querySelectorAll('script[data-hx-module]'), function (s) {
    return new Promise(function (resolve) { s.addEventListener('load', resolve); s.addEventListener('error', resolve); });
  })
).then(function () { window.__hxModulesDone = true; });
</script>`;
  return `<!doctype html>
<html lang="en"><head><meta charset="utf-8"><title>Test page</title>
<script src="/_hx/s.js"></script>
${initScript}
${o.head ?? ''}
</head><body>
${o.body ?? '<h1>Test page</h1>'}
${o.script ? `<script>${o.script}</script>` : ''}
</body></html>`;
}
