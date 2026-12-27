import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import configFor from '../vite.config.ts';
import {
  fillWorker,
  precacheList,
  pwa,
  shellList,
  workerVersion,
  type ShellBundle,
} from '../vite-pwa.ts';

const webRoot = join(import.meta.dirname, '..');

const bundleNames = [
  'index.html',
  'assets/index-AbCdEf12.js',
  'assets/index-AbCdEf12.js.map',
  'assets/index-ZyXwVu98.css',
  'assets/inter-latin-opsz-normal-Qw12Er34.woff2',
  'assets/mockServiceWorker.js',
  'assets/icon-short.png',
  '.vite/manifest.json',
];

interface Emitted {
  fileName: string;
  source: string | Uint8Array;
}

type PluginShape = {
  name: string;
  apply: (config: object, env: { command: string; mode: string }) => boolean;
  configResolved: (config: { root: string }) => void;
  generateBundle: (
    this: { emitFile: (file: Emitted) => void },
    options: object,
    bundle: object,
  ) => void;
};

function runPlugin(bundle: ShellBundle): Emitted[] {
  const plugin = pwa() as unknown as PluginShape;
  plugin.configResolved({ root: webRoot });
  const emitted: Emitted[] = [];
  plugin.generateBundle.call({ emitFile: (file) => emitted.push(file) }, {}, bundle);
  return emitted;
}

interface ChunkOptions {
  isEntry?: boolean;
  imports?: string[];
  dynamicImports?: string[];
  css?: string[];
}

/** A bundle in the shape Rollup hands to `generateBundle`: chunks with `imports` and CSS metadata. */
function bundleOf(chunks: Record<string, ChunkOptions>, assets: string[] = []): ShellBundle {
  const bundle: ShellBundle = {};
  for (const [fileName, options] of Object.entries(chunks)) {
    bundle[fileName] = {
      type: 'chunk',
      fileName,
      isEntry: options.isEntry ?? false,
      imports: options.imports ?? [],
      dynamicImports: options.dynamicImports ?? [],
      viteMetadata: { importedCss: new Set(options.css ?? []) },
    };
  }
  for (const fileName of assets) bundle[fileName] = { type: 'asset', fileName };
  return bundle;
}

const INTER = 'assets/inter-latin-opsz-normal-Qw12Er34.woff2';
const MONO = 'assets/jetbrains-mono-latin-wght-normal-Mn56Ab78.woff2';

const shellBundle = (): ShellBundle =>
  bundleOf(
    {
      'assets/index-AbCdEf12.js': {
        isEntry: true,
        imports: ['assets/vendor-Vend1234.js'],
        dynamicImports: ['assets/route-Rout1234.js'],
        css: ['assets/index-ZyXwVu98.css'],
      },
      'assets/vendor-Vend1234.js': {
        dynamicImports: ['assets/deep-Deep1234.js'],
        css: ['assets/vendor-Css12345.css'],
      },
      'assets/route-Rout1234.js': { imports: ['assets/vendor-Vend1234.js'] },
      'assets/deep-Deep1234.js': {},
      'assets/unrelated-Unre1234.js': {},
    },
    [INTER, MONO, 'index.html', 'assets/mockServiceWorker.js', '.vite/manifest.json'],
  );

describe('precacheList', () => {
  it('keeps only hashed js, css and woff2 files, root-relative and sorted', () => {
    expect(precacheList(bundleNames)).toEqual([
      '/assets/index-AbCdEf12.js',
      '/assets/index-ZyXwVu98.css',
      '/assets/inter-latin-opsz-normal-Qw12Er34.woff2',
    ]);
  });

  it('leaves out maps, HTML, the MSW worker and the build manifest', () => {
    const list = precacheList(bundleNames).join(' ');
    expect(list).not.toContain('.map');
    expect(list).not.toContain('html');
    expect(list).not.toContain('mockServiceWorker');
    expect(list).not.toContain('manifest');
  });
});

describe('shellList', () => {
  it('lists the entry, its static imports, their CSS and the two shell fonts, sorted', () => {
    const expected = [
      '/assets/index-AbCdEf12.js',
      '/assets/index-ZyXwVu98.css',
      `/${INTER}`,
      `/${MONO}`,
      '/assets/vendor-Css12345.css',
      '/assets/vendor-Vend1234.js',
    ];
    expect(shellList(shellBundle())).toEqual(expected.sort());
  });

  it('leaves out a lazy route chunk and an unrelated hashed file', () => {
    const list = shellList(shellBundle());
    expect(list).not.toContain('/assets/route-Rout1234.js');
    expect(list).not.toContain('/assets/unrelated-Unre1234.js');
  });

  it('leaves out a chunk reachable only through a dynamic import of an imported chunk', () => {
    expect(shellList(shellBundle())).not.toContain('/assets/deep-Deep1234.js');
  });

  it('leaves out the HTML, the MSW worker and the build manifest', () => {
    const list = shellList(shellBundle()).join(' ');
    expect(list).not.toContain('html');
    expect(list).not.toContain('mockServiceWorker');
    expect(list).not.toContain('manifest');
  });

  it('throws when the bundle has no entry chunk', () => {
    const bundle = bundleOf({ 'assets/route-Rout1234.js': {} }, [INTER, MONO]);
    expect(() => shellList(bundle)).toThrow(/no entry chunk/);
  });
});

describe('workerVersion and fillWorker', () => {
  it('changes the cache version when the list changes and keeps it when it does not', () => {
    const a = precacheList(bundleNames);
    const b = precacheList([...bundleNames, 'assets/other-Other1234.js']);
    expect(workerVersion(a)).toBe(workerVersion([...a]));
    expect(workerVersion(a)).not.toBe(workerVersion(b));
    expect(workerVersion(a)).toMatch(/^[0-9a-f]{12}$/);
  });

  it('fills both placeholders and throws when one is missing', () => {
    const source = "const PRECACHE = /* __PRECACHE__ */ [];\nconst VERSION = '__VERSION__';";
    expect(fillWorker(source, ['/assets/a-12345678.js'], 'abc')).toBe(
      'const PRECACHE = ["/assets/a-12345678.js"];\nconst VERSION = \'abc\';',
    );
    expect(() => fillWorker('const PRECACHE = [];', [], 'abc')).toThrow(/placeholder/);
  });
});

describe('pwa() plugin', () => {
  it('emits the worker, the manifest and the install icons under fixed names', () => {
    const emitted = runPlugin(shellBundle());
    expect(emitted.map((f) => f.fileName).sort()).toEqual([
      'apple-touch-icon.png',
      'icon-192.png',
      'icon-512.png',
      'icon-maskable-512.png',
      'manifest.webmanifest',
      'sw.js',
    ]);
  });

  it('injects the hashed list and a version into the emitted worker', () => {
    const worker = String(runPlugin(shellBundle()).find((f) => f.fileName === 'sw.js')?.source);
    expect(worker).toContain('"/assets/index-AbCdEf12.js"');
    expect(worker).not.toContain('route-Rout1234');
    expect(worker).not.toContain('__PRECACHE__');
    expect(worker).not.toContain('__VERSION__');
    expect(worker).not.toContain('mockServiceWorker');
    expect(worker).not.toContain('.js.map');
  });

  it('runs only for a build and never in mock mode or serve', () => {
    const plugin = pwa() as unknown as PluginShape;
    expect(plugin.apply({}, { command: 'build', mode: 'production' })).toBe(true);
    expect(plugin.apply({}, { command: 'build', mode: 'mock' })).toBe(false);
    expect(plugin.apply({}, { command: 'serve', mode: 'development' })).toBe(false);
    expect(plugin.apply({}, { command: 'serve', mode: 'mock' })).toBe(false);
  });

  it('is part of vite.config.ts', () => {
    const config = configFor({ mode: 'production', command: 'build' });
    const names = (config.plugins ?? []).flat().map((p) => (p as { name?: string } | null)?.name);
    expect(names).toContain('wrapt:pwa');
  });
});
