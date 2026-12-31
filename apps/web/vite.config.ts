import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { tanstackRouter } from '@tanstack/router-plugin/vite';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import { coreRouterGeneratorOptions, routerGeneratorOptions } from './router-generator.config.ts';
import { coreOnly, coreStyles } from './vite-core-only.ts';
import { fontPreload } from './vite-font-preload.ts';
import { pluginHost, sdkIndexOnlyNames } from './vite-plugin-host.ts';
import { devFrameSources, securityHeaders } from './vite-security-headers.ts';
import { favicons, pwa } from './vite-pwa.ts';
import { wsProxyRecorder } from './vite-proxy-errors.ts';

const at = (path: string) => fileURLToPath(new URL(path, import.meta.url));

/**
 * The core build: a Wrapt without plugins, with Threads and Loops only (`pnpm build:core`). Its
 * module list and route tree come from `.core/` (scripts/route-gen.ts --core), and `__WRAPT_CORE__`
 * is true, so shell code that serves a plugin only is dropped.
 */
export const CORE_ALIASES = [
  { find: /^@\/modules$/, replacement: at('./.core/modules.gen.ts') },
  { find: /^@\/routeTree\.gen$/, replacement: at('./.core/routeTree.gen.ts') },
];

export default defineConfig(({ mode }) => {
  const core = process.env.WRAPT_WEB_CORE === '1';
  const apiTarget = process.env.WRAPT_API_URL ?? 'http://localhost:8080';
  // dev/e2e.sh only: records WebSocket proxy errors so the run can tell a reset at teardown from a real one.
  const proxyRecord = process.env.WRAPT_E2E_PROXY_RECORD;
  return {
    build: {
      // dist/.vite/manifest.json is read by scripts/check-budgets.ts.
      manifest: true,
      // What the first page always loads, in two files. The bundler makes a file for every set of
      // pages that share a module, and the copy of the libraries for plugins (`shared.ts`) is one
      // more such page: without this it cut the first page into 95 files, a quarter slower on a
      // phone. The libraries are apart because they change less often than the app.
      rolldownOptions: {
        output: {
          codeSplitting: {
            groups: [
              { name: 'libraries', test: /node_modules/, tags: ['$initial'], priority: 2 },
              { name: 'app', tags: ['$initial'], priority: 1 },
            ],
          },
        },
      },
    },
    plugins: [
      // Vitest does not need the route transform; it must not rewrite generated files either.
      ...(process.env.VITEST
        ? []
        : [tanstackRouter(core ? coreRouterGeneratorOptions : routerGeneratorOptions)]),
      react(),
      // Build only: no class names of plugins in the core's sheet.
      ...(core ? [coreStyles(at('.'))] : []),
      tailwindcss(),
      // apply: 'build' keeps it out of dev and Vitest's merged config.
      fontPreload(),
      // The import map that gives plugins the app's copy of the shared libraries.
      pluginHost(),
      sdkIndexOnlyNames(),
      securityHeaders(),
      // apply: 'serve': a dev-only frame-src from WRAPT_DEV_FRAME_SRC, nothing when unset.
      devFrameSources(),
      favicons(),
      // Build only, not in `mock`: the worker, the manifest and the install icons (ADR-0116, OS3e).
      pwa(),
      // Build only: a core build with code of a plugin in it fails.
      ...(core ? [coreOnly(at('.'))] : []),
    ],
    // `mock` serves the MSW worker script from msw/; every other mode ships no extra files.
    publicDir: mode === 'mock' ? 'msw' : false,
    define: {
      __HARNESS_RELEASE__: JSON.stringify(process.env.HARNESS_RELEASE ?? 'dev'),
      __WRAPT_CORE__: JSON.stringify(core),
    },
    resolve: {
      alias: [...(core ? CORE_ALIASES : []), { find: '@', replacement: at('./src') }],
    },
    server: {
      port: Number(process.env.WRAPT_WEB_PORT ?? 5173),
      // The server checks `Origin` against the app origin, so the proxy must not rewrite it. In `mock`
      // mode MSW answers in the browser and /auth/login is a page of the SPA, so nothing is proxied.
      ...(mode === 'mock'
        ? {}
        : {
            proxy: {
              '/api': {
                target: apiTarget,
                ws: true,
                changeOrigin: false,
                ...(proxyRecord ? { configure: wsProxyRecorder(proxyRecord) } : {}),
              },
              // `/setup` is not proxied: the SPA answers it, as the server does in production with a
              // web directory (ADR-0120, OV1b). Only the `/auth/*` calls of the setup screens go through.
              '/auth': { target: apiTarget, changeOrigin: false },
            },
          }),
    },
  };
});
