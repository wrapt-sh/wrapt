import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'node:http';
import type { AddressInfo } from 'node:net';
import { resolve } from 'node:path';
import { expect, test } from '@playwright/test';
import { MAYA_STATE } from './support/users.ts';

/**
 * The service-plugin panel handshake in a real browser (PL8-3, D5, A9). A Node server on a free
 * 127.0.0.1 port is the stub panel origin; its page imports the real SDK `connect` from `/@fs/...`.
 * The sandboxed frame has an opaque origin and sends `Origin: null`, which Vite's default CORS
 * policy rejects, so the page never talks to the dev server itself: the stub proxies the dev
 * server's module paths (`/@fs/`, `/@vite/`, `/@id/`, `/node_modules/`, `/src/`) server-side and
 * answers with open CORS. Vite rewrites the imports inside the served modules to root-relative
 * paths, which resolve to the stub origin and are proxied the same way. Assumption: the dev
 * server allows workspace files (`server.fs.allow` defaults to the workspace root). The stub
 * reports to the test over `fetch`, which it answers with open CORS for the same reason.
 */

const SDK_FILE = resolve(import.meta.dirname, '../../../packages/plugin-panel-sdk/src/index.ts');
const PLUGIN = 'acme.scoring';
const PANEL = 'overview';
const TITLE = 'Scoring overview';
const RESIZE_TO = 700;

interface Report {
  kind: 'panel' | 'forged';
  event: string;
  session: string;
  [key: string]: unknown;
}

let server: Server;
let origin = '';
let upstream = '';
const reports: Report[] = [];

const CORS = {
  'Access-Control-Allow-Origin': '*',
  'Access-Control-Allow-Methods': 'POST, OPTIONS',
  'Access-Control-Allow-Headers': 'content-type',
  'Cross-Origin-Resource-Policy': 'cross-origin',
};

/** The dev server paths the panel page's module imports resolve to (served by the stub origin). */
const PROXIED = ['/@fs/', '/@vite/', '/@id/', '/node_modules/', '/src/'];

/** The shared head of both stub pages: a session id per page load and the reporter. */
function pageScript(kind: 'panel' | 'forged', body: string): string {
  return `<!doctype html><html><head><meta charset="utf-8"><title>stub ${kind}</title></head><body>
<script type="module">
const session = Math.random().toString(36).slice(2);
const report = (event, data) =>
  fetch(${JSON.stringify(origin)} + '/report', {
    method: 'POST',
    headers: { 'content-type': 'text/plain' },
    body: JSON.stringify({ kind: ${JSON.stringify(kind)}, event, session, ...data }),
  });
${body}
</script></body></html>`;
}

function panelPage(): string {
  return pageScript(
    'panel',
    `import { connect } from ${JSON.stringify(`/@fs${SDK_FILE}`)};
const client = await connect();
const theme = await client.theme();
await report('ready', { theme });
await client.resize(${String(RESIZE_TO)});
await report('resized', { height: ${String(RESIZE_TO)} });
const list = await client.data.list('leads');
await report('answer', { list });`,
  );
}

/** A frame that is not the panel: it speaks to its parent without a port or a nonce. */
function forgedPage(): string {
  return pageScript(
    'forged',
    `let received = 0;
window.addEventListener('message', () => { received += 1; });
parent.postMessage({ type: 'wrapt.hello', v: 1, nonce: 'forged' }, '*');
parent.postMessage({ v: 1, id: 'r1', type: 'navigate', nonce: 'forged', payload: { path: '/tasks' } }, '*');
setTimeout(() => { report('forged-done', { received }); }, 750);`,
  );
}

function readBody(req: IncomingMessage): Promise<string> {
  return new Promise((done) => {
    let text = '';
    req.setEncoding('utf8');
    req.on('data', (chunk: string) => {
      text += chunk;
    });
    req.on('end', () => {
      done(text);
    });
  });
}

/** Forwards a module request to the Vite dev server and relays status, type and body. */
async function proxy(req: IncomingMessage, res: ServerResponse): Promise<void> {
  const answer = await fetch(upstream + (req.url ?? '/'));
  const headers: Record<string, string> = { ...CORS };
  const type = answer.headers.get('content-type');
  if (type) {
    headers['content-type'] = type;
  }
  res.writeHead(answer.status, headers).end(Buffer.from(await answer.arrayBuffer()));
}

async function handle(req: IncomingMessage, res: ServerResponse): Promise<void> {
  const { pathname } = new URL(req.url ?? '/', origin);
  if (req.method === 'OPTIONS') {
    res.writeHead(204, CORS).end();
  } else if (req.method === 'GET' && PROXIED.some((prefix) => pathname.startsWith(prefix))) {
    await proxy(req, res);
  } else if (req.method === 'POST' && pathname === '/report') {
    reports.push(JSON.parse(await readBody(req)) as Report);
    res.writeHead(204, CORS).end();
  } else if (req.method === 'GET' && (pathname === '/panel' || pathname === '/forged')) {
    res
      .writeHead(200, { 'content-type': 'text/html; charset=utf-8', ...CORS })
      .end(pathname === '/panel' ? panelPage() : forgedPage());
  } else {
    res.writeHead(404, CORS).end();
  }
}

test.describe('a service plugin panel', () => {
  test.use({ storageState: MAYA_STATE });

  test.beforeAll(async () => {
    server = createServer((req, res) => {
      void handle(req, res);
    });
    await new Promise<void>((done) => {
      server.listen(0, '127.0.0.1', done);
    });
    origin = `http://127.0.0.1:${String((server.address() as AddressInfo).port)}`;
  });

  test.afterAll(async () => {
    await new Promise<void>((done) => {
      server.close(() => {
        done();
      });
    });
  });

  test.beforeEach(async ({ page, baseURL }) => {
    reports.length = 0;
    upstream = baseURL ?? '';

    // The real availability answer plus one enabled service plugin whose panel is the stub.
    await page.route('**/api/v1/plugins/availability', async (route) => {
      const response = await route.fetch();
      const body = (await response.json()) as { items: unknown[] };
      body.items.push({
        id: PLUGIN,
        state: 'enabled',
        panels: [{ id: PANEL, title: TITLE, url: `${origin}/panel` }],
      });
      await route.fulfill({ response, json: body });
    });
    // The host answers the panel's data.list from here, as the viewer.
    await page.route(`**/api/v1/plugins/${PLUGIN}/panel-data/**`, async (route) => {
      await route.fulfill({
        json: {
          items: [
            {
              collection: 'leads',
              key: 'northwind',
              doc: { company: 'Northwind Trading', score: 91 },
              version: 1,
              project_id: '019a0000-0000-7000-8000-000000000001',
              updated_at: '2026-11-24T10:00:00Z',
            },
          ],
          next_cursor: null,
        },
      });
    });
    await page.goto(`/plugins/${PLUGIN}/panels/${PANEL}`);
  });

  const of = (event: string, kind: Report['kind'] = 'panel') =>
    reports.filter((r) => r.kind === kind && r.event === event);

  test('connects, resizes the frame and answers requests through the SDK', async ({ page }) => {
    const frame = page.getByTitle(TITLE);
    await expect.poll(() => of('ready').length).toBe(1);
    expect(of('ready')[0]?.['theme']).toMatch(/^(light|dark)$/);

    await expect.poll(() => of('resized').length).toBe(1);
    await expect(frame).toHaveCSS('height', `${String(RESIZE_TO)}px`);

    await expect.poll(() => of('answer').length).toBe(1);
    expect(of('answer')[0]?.['list']).toMatchObject({
      items: [{ collection: 'leads', key: 'northwind', doc: { company: 'Northwind Trading' } }],
      next_cursor: null,
    });
    // Never the project id or the person the plugin attached.
    expect(JSON.stringify(of('answer')[0])).not.toContain('project_id');
  });

  test('refuses a forged hello and a forged request from another origin', async ({ page }) => {
    await expect.poll(() => of('answer').length).toBe(1);
    const url = page.url();

    // A second frame of another origin speaks to the host without a port or a nonce.
    await page.evaluate((src) => {
      const forged = document.createElement('iframe');
      forged.setAttribute('sandbox', 'allow-scripts');
      forged.src = src;
      forged.hidden = true;
      document.body.append(forged);
    }, `${origin}/forged`);
    // A message on the page's own window with a guessed nonce.
    await page.evaluate(() => {
      window.postMessage(
        { v: 1, id: 'r1', type: 'navigate', nonce: 'guessed', payload: { path: '/tasks' } },
        '*',
      );
    });

    await expect.poll(() => of('forged-done', 'forged').length).toBe(1);
    // The host never answered it: no hello, no port, no message of any kind.
    expect(of('forged-done', 'forged')[0]?.['received']).toBe(0);
    // And it did not navigate the page.
    expect(page.url()).toBe(url);
    await expect(page.getByTitle(TITLE)).toBeVisible();
  });

  test('a reload of the frame starts a new session and drops the old channel', async ({ page }) => {
    await expect.poll(() => of('answer').length).toBe(1);
    const first = of('ready')[0]?.session;
    const before = reports.filter((r) => r.session === first).length;

    // Re-navigate the connected frame: the host closes its old router on the new load (A9). That
    // close is covered by the PluginPanel jsdom test; the old document dies with the navigation,
    // so a browser-level request on the old port cannot be made, and this test can only show that
    // the old session goes quiet while a fresh one is served.
    await page.getByTitle(TITLE).evaluate((el: HTMLIFrameElement) => {
      el.src = `${el.src.split('?')[0] ?? el.src}?reload=1`;
    });

    await expect.poll(() => of('ready').length).toBe(2);
    const second = of('ready')[1]?.session;
    expect(second).toBeDefined();
    expect(second).not.toBe(first);
    // The new session is served through the new channel...
    await expect.poll(() => of('answer').filter((r) => r.session === second).length).toBe(1);
    // ...and the old session heard nothing more once it was replaced.
    expect(reports.filter((r) => r.session === first).length).toBe(before);
  });
});
