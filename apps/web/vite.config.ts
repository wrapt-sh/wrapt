import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { tanstackRouter } from '@tanstack/router-plugin/vite';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import { routerGeneratorOptions } from './router-generator.config.ts';
import { fontPreload } from './vite-font-preload.ts';
import { devFrameSources, securityHeaders } from './vite-security-headers.ts';
import { favicons, pwa } from './vite-pwa.ts';
import { wsProxyRecorder } from './vite-proxy-errors.ts';

export default defineConfig(({ mode }) => {
  const apiTarget = process.env.WRAPT_API_URL ?? 'http://localhost:8080';
  // dev/e2e.sh only: records WebSocket proxy errors so the run can tell a reset at teardown from a real one.
  const proxyRecord = process.env.WRAPT_E2E_PROXY_RECORD;
  return {
    build: {
      // dist/.vite/manifest.json is read by scripts/check-budgets.ts.
      manifest: true,
    },
    plugins: [
      // Vitest does not need the route transform; it must not rewrite generated files either.
      ...(process.env.VITEST ? [] : [tanstackRouter(routerGeneratorOptions)]),
      react(),
      tailwindcss(),
      // apply: 'build' keeps it out of dev and Vitest's merged config.
      fontPreload(),
      securityHeaders(),
      // apply: 'serve': a dev-only frame-src from WRAPT_DEV_FRAME_SRC, nothing when unset.
      devFrameSources(),
      favicons(),
      // Build only, not in `mock`: the worker, the manifest and the install icons (ADR-0116, OS3e).
      pwa(),
    ],
    // `mock` serves the MSW worker script from msw/; every other mode ships no extra files.
    publicDir: mode === 'mock' ? 'msw' : false,
    define: {
      __HARNESS_RELEASE__: JSON.stringify(process.env.HARNESS_RELEASE ?? 'dev'),
    },
    resolve: {
      alias: { '@': fileURLToPath(new URL('./src', import.meta.url)) },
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
