/**
 * Shows the screens of a plugin inside a Wrapt that runs, with every change after a second. It
 * stands between the browser and that Wrapt and answers three things itself: the files of the
 * plugin, its line in the start data, and a small script that loads the page again after a build.
 * All else goes through, so the data and the sign-in are those of the running Wrapt.
 */
import { mkdtempSync, readFileSync, rmSync, watch } from 'node:fs';
import {
  createServer,
  request as httpRequest,
  type IncomingHttpHeaders,
  type IncomingMessage,
  type RequestOptions,
  type Server,
  type ServerResponse,
} from 'node:http';
import { request as httpsRequest } from 'node:https';
import { tmpdir } from 'node:os';
import { extname, join, resolve } from 'node:path';
import type { InstalledPluginWeb } from './host.ts';
import { buildPluginWeb, describedAt, servedAs } from './build/index.ts';

const EVENTS = '/__plugin-dev/events';
const SCRIPT = '/__plugin-dev/reload.js';
/** A file of our own origin, so it needs nothing of the security policy of the page. */
const RELOAD = `new EventSource('${EVENTS}').onmessage = () => location.reload();\n`;
const TYPES: Record<string, string> = {
  '.css': 'text/css',
  '.js': 'text/javascript',
  '.json': 'application/json',
  '.md': 'text/plain; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.woff2': 'font/woff2',
};

export interface DevOptions {
  /** The web folder of the plugin. */
  root: string;
  /** The address of the running Wrapt. */
  wrapt: string;
  /** 0 takes any free port. */
  port: number;
  log?: (line: string) => void;
}

/** The start data of the running Wrapt, with this plugin as it was built a moment ago. */
export function withPlugin(bootstrap: object, plugin: InstalledPluginWeb): object {
  const { plugins } = bootstrap as { plugins?: InstalledPluginWeb[] };
  const others = (plugins ?? []).filter((other) => other.id !== plugin.id);
  return { ...bootstrap, plugins: [...others, plugin] };
}

const text = async (message: IncomingMessage): Promise<string> => {
  const parts: Buffer[] = [];
  for await (const part of message) parts.push(part as Buffer);
  return Buffer.concat(parts).toString('utf8');
};

export async function startDev({ root, wrapt, port, log = () => undefined }: DevOptions): Promise<{
  url: string;
  close: () => Promise<void>;
}> {
  const target = new URL(wrapt);
  const folder = resolve(root);
  const plugin = describedAt(folder);
  const output = mkdtempSync(join(tmpdir(), 'wrapt-plugin-dev-'));
  const pages = new Set<ServerResponse>();
  let count = 0;
  let current: InstalledPluginWeb | undefined;

  const build = async () => {
    const version = `${plugin.version}-dev.${String((count += 1))}`;
    const started = performance.now();
    const web = await buildPluginWeb({ root: folder, outDir: join(output, version) });
    current = servedAs({ ...plugin, version }, web);
    log(`Built in ${String(Math.round(performance.now() - started))} ms.`);
  };

  /** Asks the running Wrapt. Its answers must not be packed when we change them. */
  const ask = (req: IncomingMessage, headers: IncomingHttpHeaders) => {
    const options: RequestOptions = {
      method: req.method,
      // Wrapt compares the origin with its own address, to refuse requests that other sites send.
      // So only our own pages get that address, and what another site sends stays refused.
      headers: {
        ...headers,
        host: target.host,
        ...(headers.origin === `http://${headers.host ?? ''}` ? { origin: target.origin } : {}),
      },
    };
    const url = new URL(req.url ?? '/', target);
    return url.protocol === 'https:' ? httpsRequest(url, options) : httpRequest(url, options);
  };

  const own = (path: string, res: ServerResponse): boolean => {
    if (path === EVENTS) {
      res.writeHead(200, { 'Content-Type': 'text/event-stream', 'Cache-Control': 'no-store' });
      res.write('\n');
      pages.add(res);
      res.on('close', () => pages.delete(res));
      return true;
    }
    if (path === SCRIPT) {
      res.writeHead(200, { 'Content-Type': 'text/javascript', 'Cache-Control': 'no-store' });
      res.end(RELOAD);
      return true;
    }
    // Without a service worker the page is always the one from here.
    if (path === '/sw.js') {
      res.writeHead(404).end();
      return true;
    }
    if (!path.startsWith(`/plugins/${plugin.id}/`)) return false;
    // No dots or slashes in a name: only the files of the builds.
    const [, version, file] = /^\/plugins\/[^/]+\/([\w.+-]+)\/([\w.$-]+)$/.exec(path) ?? [];
    try {
      if (version === undefined || file === undefined || version === '..') throw new Error(path);
      const body = readFileSync(join(output, version, file));
      res.writeHead(200, {
        'Content-Type': TYPES[extname(file)] ?? 'application/octet-stream',
        'Cache-Control': 'no-store',
      });
      res.end(body);
    } catch {
      res.writeHead(404).end();
    }
    return true;
  };

  const forward = (req: IncomingMessage, res: ServerResponse, path: string) => {
    const page = req.method === 'GET' && (req.headers.accept ?? '').includes('text/html');
    const start = req.method === 'GET' && path === '/api/v1/bootstrap';
    const headers = { ...req.headers };
    if (page || start) {
      headers['accept-encoding'] = 'identity';
      delete headers['if-none-match'];
      delete headers['if-modified-since'];
    }
    const upstream = ask(req, headers);
    const failed = (error: unknown) => {
      if (res.headersSent) {
        res.destroy();
        return;
      }
      const reason = error instanceof Error ? error.message : String(error);
      res.writeHead(502, { 'Content-Type': 'text/plain; charset=utf-8' });
      res.end(`No good answer from Wrapt at ${target.origin}: ${reason}\n`);
    };
    upstream.on('error', failed);
    upstream.on('response', (answer) => {
      const type = answer.headers['content-type'] ?? '';
      const ok = answer.statusCode === 200;
      const plugin = current;
      const change =
        ok && start && plugin
          ? (body: string) => JSON.stringify(withPlugin(JSON.parse(body) as object, plugin))
          : ok && page && type.includes('text/html')
            ? (body: string) => body.replace('</head>', `<script src="${SCRIPT}"></script></head>`)
            : undefined;
      if (!change) {
        res.writeHead(answer.statusCode ?? 502, answer.headers);
        answer.pipe(res);
        return;
      }
      text(answer)
        .then((body) => {
          const changed = change(body);
          const kept = { ...answer.headers, 'cache-control': 'no-store' };
          delete kept['content-length'];
          delete kept.etag;
          res.writeHead(200, kept);
          res.end(changed);
        })
        .catch(failed);
    });
    req.pipe(upstream);
  };

  /** A site that points its own name to this computer gets nothing. */
  const forUs = (req: IncomingMessage) =>
    /^(?:localhost|127\.0\.0\.1):\d+$/.test(req.headers.host ?? '');

  const server: Server = createServer((req, res) => {
    if (!forUs(req)) {
      res.writeHead(403).end();
      return;
    }
    const path = (req.url ?? '/').split('?')[0] ?? '/';
    if (!own(path, res)) forward(req, res, path);
  });
  // Live updates and terminals.
  server.on('upgrade', (req, socket, head) => {
    if (!forUs(req)) {
      socket.destroy();
      return;
    }
    const upstream = ask(req, req.headers);
    const stop = () => socket.destroy();
    socket.on('error', stop);
    upstream.on('error', stop);
    upstream.on('response', stop);
    upstream.on('upgrade', (answer, other, first) => {
      const lines = answer.rawHeaders.flatMap((name, i, all) =>
        i % 2 === 0 ? [`${name}: ${all[i + 1] ?? ''}`] : [],
      );
      socket.write(['HTTP/1.1 101 Switching Protocols', ...lines, '', ''].join('\r\n'));
      socket.write(first);
      other.write(head);
      other.on('error', stop).pipe(socket).pipe(other);
    });
    upstream.end();
  });

  try {
    await build();
  } catch (error) {
    rmSync(output, { recursive: true, force: true });
    throw error;
  }

  // One build at a time; changes that come during one lead to one more.
  let running: Promise<void> | undefined;
  let again = false;
  const rebuild = () => {
    if (running) {
      again = true;
      return;
    }
    running = build()
      .then(
        () => {
          for (const page of pages) page.write('data: built\n\n');
        },
        (error: unknown) => {
          log(error instanceof Error ? error.message : String(error));
        },
      )
      .finally(() => {
        running = undefined;
        if (!again) return;
        again = false;
        rebuild();
      });
  };
  let timer: NodeJS.Timeout | undefined;
  const watcher = watch(folder, { recursive: true }, (_event, file) => {
    if (file?.split(/[\\/]/).includes('node_modules')) return;
    clearTimeout(timer);
    timer = setTimeout(rebuild, 50);
  });

  await new Promise<void>((done, fail) => {
    server.once('error', fail).listen(port, '127.0.0.1', done);
  });
  const address = server.address();
  const taken = typeof address === 'object' && address ? address.port : port;
  return {
    // The same name as in most sign-in settings, and cookies do not look at the port.
    url: `http://localhost:${String(taken)}`,
    async close() {
      watcher.close();
      clearTimeout(timer);
      await running;
      const closed = new Promise((done) => server.close(done));
      server.closeAllConnections();
      await closed;
      rmSync(output, { recursive: true, force: true });
    },
  };
}
