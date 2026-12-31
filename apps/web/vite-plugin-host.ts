import { createHash } from 'node:crypto';
import { fileName, SHARED_LIBRARIES, shimText } from '@wrapt/plugin-web-sdk/shared';
import type { Plugin } from 'vite';

/** The files that lead a plugin to the app's copy of each shared library, by specifier. */
export const SHIMS: ReadonlyMap<string, { fileName: string; text: string }> = new Map(
  Object.keys(SHARED_LIBRARIES).map((specifier) => {
    const text = shimText(specifier);
    const hash = createHash('sha256').update(text).digest('hex').slice(0, 10);
    // Under /assets/ and with a hash, like every file of the build: the server lets browsers keep it.
    return [specifier, { fileName: `assets/shared-${fileName(specifier)}-${hash}.js`, text }];
  }),
);

/** The text of the page's import map. */
export const importMapText = (): string =>
  JSON.stringify({
    imports: Object.fromEntries([...SHIMS].map(([name, shim]) => [name, `/${shim.fileName}`])),
  });

/**
 * Says that the SDK's index has no code of its own. Without it the bundler keeps the order in which
 * the index would run every file it names, and the first page then loads each of them that anything
 * uses: with the shared copy for plugins, that is all of them.
 */
export function sdkIndexOnlyNames(): Plugin {
  return {
    name: 'wrapt:sdk-index-only-names',
    apply: 'build',
    transform: {
      filter: { id: /\/src\/shell\/sdk\/index\.ts$/ },
      handler: (code) => ({ code, moduleSideEffects: false }),
    },
  };
}

/**
 * Lets the page load plugins (`src/shell/plugin-host`): an import map in the page's head and the
 * small files it names. They cost a page without plugins one short line of HTML; nothing asks for
 * the files until a plugin's code does.
 */
export function pluginHost(): Plugin {
  return {
    name: 'wrapt:plugin-host',
    // The browser wants the map before the first module; Vite's own tags come after it.
    transformIndexHtml: {
      order: 'pre',
      handler: () => [
        {
          tag: 'script',
          attrs: { type: 'importmap' },
          children: importMapText(),
          injectTo: 'head-prepend',
        },
      ],
    },
    generateBundle() {
      for (const { fileName: name, text } of SHIMS.values()) {
        this.emitFile({ type: 'asset', fileName: name, source: text });
      }
    },
    configureServer(server) {
      const files = new Map([...SHIMS.values()].map((shim) => [`/${shim.fileName}`, shim.text]));
      server.middlewares.use((req, res, next) => {
        const text = files.get((req.url ?? '').split('?')[0] ?? '');
        if (text === undefined) {
          next();
          return;
        }
        res.setHeader('Content-Type', 'text/javascript');
        res.end(text);
      });
    },
  };
}
