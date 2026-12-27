import { createHash } from 'node:crypto';
import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import type { HtmlTagDescriptor, Plugin } from 'vite';
import { REQUIRED_FONTS } from './vite-font-preload.ts';

/** Hashed build files the worker may precache; keep in step with `HASHED_ASSET` in pwa/sw.js. */
const HASHED_ASSET = /^assets\/.*-[\w-]{8,}\.(?:js|css|woff2)$/;

/** Files copied from `pwa/` to the site root under their own names. */
const STATIC_FILES = [
  'manifest.webmanifest',
  'icon-192.png',
  'icon-512.png',
  'icon-maskable-512.png',
  'apple-touch-icon.png',
];

/** Root-relative paths of the hashed js, css and woff2 files in the bundle (no maps, no HTML), sorted. */
export function precacheList(fileNames: string[]): string[] {
  return fileNames
    .filter((name) => HASHED_ASSET.test(name))
    .map((name) => `/${name}`)
    .sort();
}

/** The part of a Rollup chunk `shellList` reads; a real `OutputChunk` fits it. */
export interface ShellChunk {
  type: 'chunk';
  fileName: string;
  isEntry: boolean;
  /** Static imports only (file names); dynamic imports are a separate field and never followed. */
  imports: string[];
  dynamicImports?: string[];
  viteMetadata?: { importedCss: Set<string> };
}

/** An emitted asset: only its name matters here. */
export interface ShellAsset {
  type: 'asset';
  fileName: string;
}

export type ShellBundle = Record<string, ShellChunk | ShellAsset>;

/**
 * The app shell (ADR-0116): the entry chunk and everything it imports statically, their CSS and
 * the two fonts the page preloads, as root-relative hashed paths, sorted. Lazy chunks are left
 * out; the worker stores them the first time they are fetched. Throws when the bundle has no
 * entry chunk, because a build that precaches nothing is worse than a failed build.
 */
export function shellList(bundle: ShellBundle): string[] {
  const entries = Object.values(bundle).filter(
    (item): item is ShellChunk => item.type === 'chunk' && item.isEntry,
  );
  if (entries.length === 0) throw new Error('vite-pwa: no entry chunk in the bundle');
  const files = new Set<string>();
  const seen = new Set<string>();
  const visit = (name: string): void => {
    if (seen.has(name)) return;
    seen.add(name);
    const item = bundle[name];
    if (item?.type !== 'chunk') return;
    files.add(item.fileName);
    for (const css of item.viteMetadata?.importedCss ?? []) files.add(css);
    for (const imported of item.imports) visit(imported);
  };
  for (const entry of entries) visit(entry.fileName);
  for (const font of REQUIRED_FONTS) {
    for (const name of Object.keys(bundle)) {
      if (font.test(name)) files.add(name);
    }
  }
  return precacheList([...files]);
}

/** The cache version: a short hash of the precache list, so a new build gets a new cache name. */
export function workerVersion(list: string[]): string {
  return createHash('sha256').update(list.join('\n')).digest('hex').slice(0, 12);
}

/** Fills the two placeholders of `pwa/sw.js`; throws when the source no longer has them. */
export function fillWorker(source: string, list: string[], version: string): string {
  const listMarker = '/* __PRECACHE__ */ []';
  const versionMarker = '__VERSION__';
  if (!source.includes(listMarker) || !source.includes(versionMarker)) {
    throw new Error('vite-pwa: pwa/sw.js lost its __PRECACHE__ or __VERSION__ placeholder');
  }
  return source
    .replace(listMarker, () => JSON.stringify(list))
    .replace(versionMarker, () => version);
}

/** The `--chrome` values of tokens.css: light (the `:root` block) and dark (the first dark block). */
export function chromeColors(tokensCss: string): { light: string; dark: string } {
  const values = [...tokensCss.matchAll(/--chrome:\s*(#[0-9a-fA-F]{6})\s*;/g)].map((m) =>
    (m[1] ?? '').toLowerCase(),
  );
  const [light, dark] = values;
  if (light === undefined || dark === undefined) {
    throw new Error('vite-pwa: --chrome not found in tokens.css');
  }
  return { light, dark };
}

/** One `theme-color` meta per colour scheme, with the colours of the `--chrome` token (no literals in source). */
export function themeColorTags(tokensCss: string): HtmlTagDescriptor[] {
  const { light, dark } = chromeColors(tokensCss);
  return [
    { scheme: 'light', color: light },
    { scheme: 'dark', color: dark },
  ].map(({ scheme, color }) => ({
    tag: 'meta',
    attrs: { name: 'theme-color', content: color, media: `(prefers-color-scheme: ${scheme})` },
    injectTo: 'head',
  }));
}

/** Build-only plugin (not in `mock` mode, where MSW owns the worker slot): emits the worker, the manifest and the icons. */
export function pwa(): Plugin {
  let dir = '';
  return {
    name: 'wrapt:pwa',
    apply: (_config, env) => env.command === 'build' && env.mode !== 'mock',
    configResolved(config) {
      dir = join(config.root, 'pwa');
    },
    transformIndexHtml() {
      const tokens = join(dir, '..', '..', '..', 'packages', 'ui', 'src', 'tokens.css');
      return themeColorTags(readFileSync(tokens, 'utf8'));
    },
    generateBundle(_options, bundle) {
      const list = shellList(bundle);
      const worker = fillWorker(
        readFileSync(join(dir, 'sw.js'), 'utf8'),
        list,
        workerVersion(list),
      );
      this.emitFile({ type: 'asset', fileName: 'sw.js', source: worker });
      for (const name of STATIC_FILES) {
        this.emitFile({ type: 'asset', fileName: name, source: readFileSync(join(dir, name)) });
      }
    },
  };
}

/** The browser tab icon is available in every mode, independently of the production worker. */
export function favicons(): Plugin {
  let dir = '';
  const files = new Map([
    ['favicon.svg', 'image/svg+xml'],
    ['favicon-32.png', 'image/png'],
  ]);
  return {
    name: 'wrapt:favicons',
    configResolved(config) {
      dir = join(config.root, 'pwa');
    },
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const name = (req.url ?? '').split('?')[0]?.slice(1) ?? '';
        const type = files.get(name);
        if (!type || (req.method !== 'GET' && req.method !== 'HEAD')) {
          next();
          return;
        }
        const source = readFileSync(join(dir, name));
        res.setHeader('Content-Type', type);
        res.setHeader('Content-Length', source.length);
        res.setHeader('Cache-Control', 'no-cache');
        res.end(req.method === 'HEAD' ? undefined : source);
      });
    },
    generateBundle() {
      for (const name of files.keys()) {
        this.emitFile({ type: 'asset', fileName: name, source: readFileSync(join(dir, name)) });
      }
    },
  };
}
