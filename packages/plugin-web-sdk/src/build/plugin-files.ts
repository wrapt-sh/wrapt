/** The Vite plugin that turns the files of a plugin into modules that Wrapt loads. */
import { existsSync, globSync } from 'node:fs';
import { join, sep } from 'node:path';
import type { Plugin } from 'vite';
import { SHARED_LIBRARIES } from '../shared.ts';
import { PluginBuildError, refusal } from './check.ts';
import { classesOf, jsxModule, markModule, reactModule, strayRules } from './mark.ts';
import { pluginSheet, utilitiesAmong } from './styles.ts';

export const ENTRY = 'wrapt-plugin:entry';
export const JSX_SOURCE = 'wrapt-plugin:react';
const STYLES = 'wrapt-plugin:styles.css';
const MARK = 'wrapt-plugin:mark';
const ROUTER = 'wrapt-plugin:router';
const OWN = '\0';

export interface PluginFilesOptions {
  /** The web folder: `manifest.ts` and `routes/`. */
  root: string;
  mark: string;
  /**
   * For a plugin whose files are still a part of the app (`apps/web/src/modules/<id>`): what its
   * imports are called in the SDK. Its `createFileRoute` becomes the SDK's `pluginRoute`.
   */
  inApp?: Readonly<Record<string, string>> | undefined;
  /** Packages of this repository that such a plugin takes along: each gets a copy of its own. */
  takes?: readonly string[] | undefined;
}

/** Every file in `routes/` that is a page: it exports \`Route\`. */
export const routeFiles = (root: string): string[] =>
  globSync('routes/**/*.{ts,tsx}', { cwd: root })
    .filter((file) => !/\.(?:test|stories|spec|visual)\.tsx?$/.test(file))
    .sort();

function entryModule(root: string): string {
  const manifest = ['manifest.ts', 'manifest.tsx'].find((file) => existsSync(join(root, file)));
  if (!manifest) throw new PluginBuildError(`${root} has no manifest.ts`);
  const routes = routeFiles(root);
  return [
    `import ${JSON.stringify(STYLES)};`,
    `import manifest from ${JSON.stringify(join(root, manifest))};`,
    ...routes.map(
      (file, i) =>
        `import { Route as route${String(i)} } from ${JSON.stringify(join(root, file))};`,
    ),
    `export default { modules: [manifest].flat(), routes: [${routes.map((_, i) => `route${String(i)}`).join(', ')}] };`,
  ].join('\n');
}

export function pluginFiles({ root, mark, inApp, takes = [] }: PluginFilesOptions): Plugin {
  const isOwn = (importer: string | undefined): boolean =>
    importer !== undefined && importer.startsWith(root + sep) && !importer.includes('node_modules');
  const names = (library: string) => SHARED_LIBRARIES[library]?.names ?? [];
  const virtual: Record<string, () => string | Promise<string>> = {
    [ENTRY]: () => entryModule(root),
    [STYLES]: () => pluginSheet([root], mark),
    [MARK]: () => markModule(mark),
    [`${JSX_SOURCE}/jsx-runtime`]: () => jsxModule(MARK),
    [JSX_SOURCE]: () => reactModule(MARK, names('react')),
    [ROUTER]: () => `
      export { ${names('@tanstack/react-router')
        .filter((name) => name !== 'createFileRoute')
        .join(', ')} } from '@tanstack/react-router';
      export { pluginRoute as createFileRoute } from '@wrapt/plugin-web-sdk';`,
  };
  return {
    name: 'wrapt:plugin-files',
    enforce: 'pre',
    resolveId(source, importer) {
      if (source in virtual) return OWN + source;
      const wanted = isOwn(importer) ? (inApp?.[source] ?? source) : source;
      if (isOwn(importer) && wanted === 'react') return OWN + JSX_SOURCE;
      if (isOwn(importer) && inApp && wanted === '@tanstack/react-router') return OWN + ROUTER;
      if (isOwn(importer) && takes.includes(wanted)) return null;
      const reason = refusal(wanted) ?? (inApp && isOwn(importer) ? inAppOnly(wanted) : undefined);
      if (reason !== undefined) {
        throw new PluginBuildError(`${importer ?? root}\n  ${reason}`);
      }
      return wanted in SHARED_LIBRARIES ? { id: wanted, external: true } : null;
    },
    load(id) {
      return id.startsWith(OWN) ? virtual[id.slice(1)]?.() : undefined;
    },
    transform: {
      order: 'pre',
      filter: { id: /\.css$/ },
      async handler(code, id) {
        if (!isOwn(id)) return;
        const taken = await utilitiesAmong(classesOf(code));
        const stray = strayRules(code, id, (name) => taken.has(name));
        if (stray.length === 0) return;
        throw new PluginBuildError(
          `These rules would change the screens of Wrapt. Start each selector with a class that only the plugin has:\n  ${stray.join('\n  ')}`,
        );
      },
    },
  };
}

const inAppOnly = (specifier: string): string | undefined =>
  specifier.startsWith('@/')
    ? `"${specifier}" is a file of the app and not a part of the SDK.`
    : undefined;
