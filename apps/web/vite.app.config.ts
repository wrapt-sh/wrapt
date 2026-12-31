import react from '@vitejs/plugin-react';
import tailwindcss from '@tailwindcss/vite';
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';

const at = (path: string) => fileURLToPath(new URL(path, import.meta.url));

/**
 * The setup screens for the desktop app (ADR-0130 section 3): the browser's own screens, built into
 * the app's local pages so that they can ask before any Wrapt runs. Relative addresses, because the
 * page stands in a folder; no preload helper, because the page may not fetch.
 */
export default defineConfig({
  root: at('./src/shell/setup/app'),
  base: './',
  publicDir: false,
  build: {
    outDir: at('../desktop/shell-ui/setup'),
    emptyOutDir: true,
    modulePreload: false,
    // The app's web views: WKWebView of macOS 13, WebKitGTK 4.1 and WebView2.
    target: ['safari16', 'chrome110'],
  },
  plugins: [react(), tailwindcss()],
  // `WRAPT_WEB_CORE=1`: the screens of a Wrapt without plugins, as in vite.config.ts.
  define: { __WRAPT_CORE__: JSON.stringify(process.env.WRAPT_WEB_CORE === '1') },
});
