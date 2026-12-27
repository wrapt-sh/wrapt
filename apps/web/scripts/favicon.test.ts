import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { build, createServer } from 'vite';
import { describe, expect, it } from 'vitest';
import configFor from '../vite.config.ts';

const root = join(import.meta.dirname, '..');

describe('favicon delivery', () => {
  for (const mode of ['production', 'mock']) {
    it(`emits both icons in a ${mode} build`, async () => {
      const config = configFor({ mode, command: 'build' });
      const result = await build({
        configFile: false,
        root,
        mode,
        // A minimal bundle exercises the real favicon build hook without compiling the app.
        plugins: (config.plugins ?? []).filter(
          (plugin) => plugin && 'name' in plugin && plugin.name === 'wrapt:favicons',
        ),
        publicDir: false,
        logLevel: 'silent',
        build: { write: false, rolldownOptions: { input: join(root, 'pwa/sw.js') } },
      });
      if (Array.isArray(result) || !('output' in result)) throw new Error('No build output');
      for (const file of ['favicon.svg', 'favicon-32.png']) {
        const asset = result.output.find((item) => item.fileName === file);
        expect(asset?.type).toBe('asset');
        if (asset?.type !== 'asset') throw new Error(`Missing ${file}`);
        expect(Buffer.from(asset.source)).toEqual(readFileSync(join(root, 'pwa', file)));
      }
    });
  }

  for (const mode of ['development', 'mock']) {
    it(`serves the logo as images instead of SPA HTML in ${mode}`, async () => {
      const config = configFor({ mode, command: 'serve' });
      const server = await createServer({
        configFile: false,
        root,
        mode,
        plugins: config.plugins ?? [],
        publicDir: false,
        server: { host: '127.0.0.1', port: 0 },
      });
      try {
        await server.listen();
        const address = server.httpServer?.address();
        if (!address || typeof address === 'string') throw new Error('No server address');
        const origin = `http://127.0.0.1:${String(address.port)}`;
        for (const [file, type] of [
          ['favicon.svg', 'image/svg+xml'],
          ['favicon-32.png', 'image/png'],
        ] as const) {
          const response = await fetch(`${origin}/${file}?v=logo`);
          expect(response.status).toBe(200);
          expect(response.headers.get('content-type')).toContain(type);
          expect(Buffer.from(await response.arrayBuffer())).toEqual(
            readFileSync(join(root, 'pwa', file)),
          );
          const head = await fetch(`${origin}/${file}`, { method: 'HEAD' });
          expect(head.headers.get('content-type')).toContain(type);
          expect(await head.text()).toBe('');
        }
      } finally {
        await server.close();
      }
    });
  }
});
