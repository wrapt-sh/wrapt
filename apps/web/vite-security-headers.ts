import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import type { Plugin } from 'vite';

const SOURCE = fileURLToPath(new URL('./security-headers.json', import.meta.url));

/**
 * Build-only plugin: emits `security-headers.json` into `dist/`, where `wrapt-server` reads the
 * policy it serves with the app (`[web] dir`, ADR-0116).
 */
export function securityHeaders(): Plugin {
  return {
    name: 'wrapt:security-headers',
    apply: 'build',
    generateBundle() {
      this.emitFile({
        type: 'asset',
        fileName: 'security-headers.json',
        source: readFileSync(SOURCE, 'utf8'),
      });
    },
  };
}

const FORBIDDEN = /[\s*'";,]/;

/**
 * The dev server's `frame-src` directive from `WRAPT_DEV_FRAME_SRC` (a comma-separated list of
 * bare http(s) origins), or `undefined` when the variable is unset or blank. An entry that is not
 * exactly its own origin (a path, query, credentials, wildcard, quote, semicolon, whitespace, an
 * empty segment) throws an Error naming it.
 */
export function devFrameSource(env: Record<string, string | undefined>): string | undefined {
  const raw = env.WRAPT_DEV_FRAME_SRC;
  if (raw === undefined || raw.trim() === '') return undefined;
  const origins: string[] = [];
  for (const part of raw.split(',')) {
    const entry = part.trim();
    let valid = false;
    if (entry !== '' && !FORBIDDEN.test(entry) && /^https?:\/\//.test(entry)) {
      try {
        valid = new URL(entry).origin === entry;
      } catch {
        valid = false;
      }
    }
    if (!valid) {
      throw new Error(
        `WRAPT_DEV_FRAME_SRC: "${entry}" is not a bare http(s) origin such as http://127.0.0.1:9001`,
      );
    }
    if (!origins.includes(entry)) origins.push(entry);
  }
  return `frame-src 'self' ${origins.join(' ')}`;
}

/**
 * Dev-only plugin: with `WRAPT_DEV_FRAME_SRC` set, every dev response carries
 * `Content-Security-Policy: frame-src 'self' <origins>`, so a service plugin's panel on those
 * origins can be framed. Unset: no header, as before. An invalid value stops the server at start.
 */
export function devFrameSources(env: Record<string, string | undefined> = process.env): Plugin {
  return {
    name: 'wrapt:dev-frame-sources',
    apply: 'serve',
    configureServer(server) {
      const directive = devFrameSource(env);
      if (directive === undefined) return;
      server.middlewares.use((_req, res, next) => {
        res.setHeader('Content-Security-Policy', directive);
        next();
      });
    },
  };
}
