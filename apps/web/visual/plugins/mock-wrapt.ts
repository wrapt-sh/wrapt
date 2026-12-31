/**
 * A Wrapt that is a Node server: a release build with its real headers, the plugins' files, and the
 * mock API of the tests behind `/api`. It stands in for the server where a browser must see real
 * requests: `measure.ts`, and `wrapt-plugin-web dev`.
 *
 *   node visual/plugins/mock-wrapt.ts [none|tasks|all] [port]
 */
import { readFileSync } from 'node:fs';
import { createServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { join, resolve } from 'node:path';
import { gzipSync } from 'node:zlib';
import type { HttpHandler } from 'msw';
import { createServer as createVite } from 'vite';
import type { InstalledPluginWeb } from '@wrapt/plugin-web-sdk/host';
import { createVisualServer } from '../serve.ts';

const root = resolve(import.meta.dirname, '../..');
export const RELEASE = resolve(root, 'dist-plugins');

export const installedPlugins = (): InstalledPluginWeb[] =>
  JSON.parse(readFileSync(join(RELEASE, 'installed.json'), 'utf8')) as InstalledPluginWeb[];

type Answer = (request: Request) => Promise<Response | undefined>;

/** The mock keeps its session in the storage of the page. */
function storageOfAPage(): Pick<Storage, 'getItem' | 'setItem' | 'removeItem'> {
  const items = new Map<string, string>();
  return {
    getItem: (key) => items.get(key) ?? null,
    setItem: (key, value) => void items.set(key, value),
    removeItem: (key) => void items.delete(key),
  };
}

/** The handlers of the mock, loaded as the core build loads them. */
async function mockApi(): Promise<{
  answer: Answer;
  install: (plugins: readonly InstalledPluginWeb[]) => void;
  close: () => Promise<void>;
}> {
  process.env.WRAPT_WEB_CORE = '1';
  for (const name of ['localStorage', 'sessionStorage']) {
    Object.defineProperty(globalThis, name, { value: storageOfAPage(), configurable: true });
  }
  const { default: config } = await import('../../vite.config.ts');
  const { resolve: paths, define } = config({ mode: 'mock', command: 'serve' });
  const vite = await createVite({
    configFile: false,
    root,
    mode: 'mock',
    appType: 'custom',
    logLevel: 'error',
    ...(paths ? { resolve: paths } : {}),
    ...(define ? { define } : {}),
    server: { middlewareMode: true, ws: false, watch: null },
    optimizeDeps: { noDiscovery: true },
  });
  const load = <T>(file: string) => vite.ssrLoadModule(file) as Promise<T>;
  const [{ handlers }, { installMockPlugins }, { seedCoreWorld }, { getResponse }] =
    await Promise.all([
      load<{ handlers: HttpHandler[] }>('/src/mocks/handlers.ts'),
      load<{ installMockPlugins: (json: string | null) => void }>('/src/mocks/installed.ts'),
      load<{ seedCoreWorld: () => void }>('/src/mocks/core-world.ts'),
      import('msw'),
    ]);
  seedCoreWorld();
  return {
    // The handlers name paths without a host.
    answer: (request) => getResponse(handlers, request, { baseUrl: new URL(request.url).origin }),
    install: (plugins) => {
      installMockPlugins(JSON.stringify(plugins));
    },
    close: () => vite.close(),
  };
}

/** Packs text as the server does, once for each file. */
function packed(): (path: string, type: string, body: Buffer) => Buffer | undefined {
  const kept = new Map<string, Buffer>();
  return (path, type, body) => {
    if (body.byteLength < 1024 || !/text|javascript|json|svg/.test(type)) return undefined;
    if (path.startsWith('/api/')) return gzipSync(body);
    const known = kept.get(path) ?? gzipSync(body);
    kept.set(path, known);
    return known;
  };
}

export interface MockWrapt {
  url: string;
  /** Sets the installed plugins for the pages that open from now on. */
  install: (plugins: readonly InstalledPluginWeb[]) => void;
  /** Serves another folder of `RELEASE` with the same data. */
  serve: (build: string) => void;
  close: () => Promise<void>;
}

export async function startMockWrapt(port = 0): Promise<MockWrapt> {
  const api = await mockApi();
  // A release build leaves the sign-in page to the server. The mock has one session, for everyone.
  const signIn = await api.answer(
    new Request('http://localhost/auth/password/sign-in', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', Origin: 'http://localhost' },
      body: JSON.stringify({ email: 'maya@wrapt.example', password: 'mock-password-example' }),
    }),
  );
  if (!signIn?.ok) throw new Error(`The mock refused the sign-in: ${String(signIn?.status)}`);
  const pack = packed();
  let build = 'run-time';
  const servers = new Map<string, ReturnType<typeof createVisualServer>>();
  const filesOf = (name: string) => {
    const known = servers.get(name) ?? createVisualServer(join(RELEASE, name), { policy: true });
    servers.set(name, known);
    return known;
  };

  /** Sends what a handler writes, packed, and lets the browser keep the files that never change. */
  const send = (path: string, response: ServerResponse, status: number, body: Buffer) => {
    const type = String(response.getHeader('Content-Type'));
    const wanted = response.req.headers['accept-encoding']?.includes('gzip') === true;
    const small = wanted
      ? pack(`${build}${path}`.replace(/^[\w-]+(?=\/api\/)/, ''), type, body)
      : undefined;
    if (small) response.setHeader('Content-Encoding', 'gzip');
    if (/^\/(?:assets|plugins)\//.test(path) && status === 200) {
      response.setHeader('Cache-Control', 'public, max-age=31536000, immutable');
    }
    response.setHeader('Content-Length', (small ?? body).byteLength);
    response.writeHead(status);
    response.end(small ?? body);
  };

  /** False when no handler knows the path: then it is a page. */
  const callApi = async (message: IncomingMessage, response: ServerResponse): Promise<boolean> => {
    const parts: Buffer[] = [];
    for await (const part of message) parts.push(part as Buffer);
    const body = Buffer.concat(parts);
    const request = new Request(new URL(message.url ?? '/', url), {
      method: message.method ?? 'GET',
      headers: Object.entries(message.headers).flatMap(([name, value]) =>
        typeof value === 'string' ? [[name, value] as [string, string]] : [],
      ),
      ...(body.byteLength > 0 ? { body } : {}),
    });
    const answer = await api.answer(request);
    const { pathname } = new URL(request.url);
    if (!answer && !pathname.startsWith('/api/')) return false;
    for (const [name, value] of answer?.headers ?? []) {
      if (name !== 'content-length') response.setHeader(name, value);
    }
    const sent = Buffer.from((await answer?.arrayBuffer()) ?? new ArrayBuffer(0));
    send(pathname, response, answer?.status ?? 404, sent);
    return true;
  };

  const serveFile = (path: string, message: IncomingMessage, response: ServerResponse) => {
    // The static server writes a whole file at once: take it and pack it.
    let status = 200;
    const whole = {
      writeHead(code: number) {
        status = code;
        return response;
      },
      end(body?: Buffer) {
        Reflect.deleteProperty(response, 'writeHead');
        Reflect.deleteProperty(response, 'end');
        send(path, response, status, body ?? Buffer.alloc(0));
        return response;
      },
    };
    Object.assign(response, whole);
    filesOf(build).emit('request', message, response);
  };

  const server = createServer((message, response) => {
    const path = (message.url ?? '/').split('?')[0] ?? '/';
    if (!/^\/(?:api|auth)\//.test(path)) {
      serveFile(path, message, response);
      return;
    }
    callApi(message, response).then(
      (known) => {
        if (!known) serveFile(path, message, response);
      },
      (error: unknown) => {
        console.error(path, error);
        response.destroy();
      },
    );
  });
  await new Promise<void>((done) => server.listen(port, '127.0.0.1', done));
  const address = server.address();
  const url = `http://localhost:${String(typeof address === 'object' && address ? address.port : port)}`;
  return {
    url,
    install: api.install,
    serve: (next) => {
      build = next;
    },
    async close() {
      const closed = new Promise((done) => server.close(done));
      server.closeAllConnections();
      await closed;
      await api.close();
    },
  };
}

if (import.meta.main) {
  const [which = 'all', port = '4720'] = process.argv.slice(2);
  const wrapt = await startMockWrapt(Number(port));
  const plugins = installedPlugins();
  wrapt.install(which === 'none' ? [] : which === 'tasks' ? plugins.slice(0, 1) : plugins);
  console.log(`Mock Wrapt: ${wrapt.url}`);
}
