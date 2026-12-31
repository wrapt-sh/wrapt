import { readFileSync, realpathSync, statSync } from 'node:fs';
import { createServer } from 'node:http';
import { extname, resolve, sep } from 'node:path';

const contentTypes: Readonly<Record<string, string>> = {
  '.js': 'text/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.html': 'text/html; charset=utf-8',
  '.woff2': 'font/woff2',
  '.svg': 'image/svg+xml; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.png': 'image/png',
};

/** The headers of a build, as the server makes them of its `security-headers.json`. */
function securityHeaders(file: string): Record<string, string> {
  const { content_security_policy: policy, headers } = JSON.parse(readFileSync(file, 'utf8')) as {
    content_security_policy: Record<string, string[]>;
    headers: Record<string, string>;
  };
  const directives = Object.entries(policy).map(([name, from]) => [name, ...from].join(' '));
  return { ...headers, 'Content-Security-Policy': directives.join('; ') };
}

/**
 * No Vite or other runtime dependencies: the container only serves the host's mock build. With
 * `policy` it sends the build's own security headers, as the server does.
 */
export function createVisualServer(
  directory = resolve(import.meta.dirname, '../dist-visual'),
  { policy = false }: { policy?: boolean } = {},
) {
  const root = realpathSync(directory);
  const insideRoot = (file: string) => file === root || file.startsWith(`${root}${sep}`);

  const headers = policy ? securityHeaders(resolve(root, 'security-headers.json')) : {};

  return createServer((request, response) => {
    for (const [name, value] of Object.entries(headers)) response.setHeader(name, value);
    if (request.method !== 'GET' && request.method !== 'HEAD') {
      response.writeHead(405, { Allow: 'GET, HEAD' }).end();
      return;
    }

    let pathname: string;
    try {
      // Do not use URL.pathname: URL normalization would erase literal ../ segments first.
      pathname = decodeURIComponent((request.url ?? '/').split('?')[0] ?? '/');
    } catch {
      response.writeHead(400).end();
      return;
    }
    if (!pathname.startsWith('/') || pathname.includes('\0') || pathname.includes('\\')) {
      response.writeHead(400).end();
      return;
    }

    let file = resolve(root, `.${pathname}`);
    if (!insideRoot(file)) {
      response.writeHead(403).end();
      return;
    }

    try {
      if (!statSync(file, { throwIfNoEntry: false })?.isFile()) {
        // Only a known asset extension is a missing file; `/admin/threads.skills` is a route.
        if (extname(pathname) in contentTypes) {
          response.writeHead(404).end();
          return;
        }
        file = resolve(root, 'index.html');
      }
      // A symlink under dist-visual must not expose anything outside the build either.
      file = realpathSync(file);
      if (!insideRoot(file)) {
        response.writeHead(403).end();
        return;
      }
      const body = readFileSync(file);
      response.setHeader('Content-Type', contentTypes[extname(file)] ?? 'application/octet-stream');
      response.setHeader('Content-Length', body.byteLength);
      response.setHeader('Cache-Control', 'no-store');
      if (pathname === '/mockServiceWorker.js') response.setHeader('Service-Worker-Allowed', '/');
      response.writeHead(200);
      response.end(request.method === 'HEAD' ? undefined : body);
    } catch (error) {
      response.writeHead((error as NodeJS.ErrnoException).code === 'ENOENT' ? 404 : 500).end();
    }
  });
}

if (import.meta.main) {
  // `serve.ts core`: the build without plugins, one port up; then the two of `plugins/build.ts`.
  const builds = ['', 'core', 'plugins/run-time', 'plugins/built-in'];
  const name = process.argv[2] ?? '';
  const port = Number(process.env.WRAPT_VISUAL_PORT ?? '4710') + builds.indexOf(name);
  const directory = resolve(
    import.meta.dirname,
    name === '' ? '../dist-visual' : `../dist-visual-${name}`,
  );
  createVisualServer(directory, { policy: name.startsWith('plugins/') }).listen(
    port,
    '127.0.0.1',
    () => {
      console.log(`Visual mock build: http://127.0.0.1:${String(port)}`);
    },
  );
}
