/**
 * Turns the web folder of a plugin into the \`web/\` part of its package: the entry file, the parts
 * it loads later, the style sheet, and \`plugin-web.json\`, which tells Wrapt about them.
 */
import { spawn } from 'node:child_process';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { build as viteBuild, parseSync, type InlineConfig, type Rolldown } from 'vite';
import { SDK_VERSION, type PluginWebFile, type PluginWebModule } from '../host.ts';
import { missingNames, PluginBuildError } from './check.ts';
import { markOf } from './mark.ts';
import { ENTRY, JSX_SOURCE, pluginFiles, type PluginFilesOptions } from './plugin-files.ts';

export { PluginBuildError } from './check.ts';

export interface PluginBuildOptions {
  /** The web folder of the plugin: \`manifest.ts\` and \`routes/\`. */
  root: string;
  /** Where the files go; it is emptied first. */
  outDir: string;
  /** The plugin's id; by default the one in \`wrapt-plugin.json\` next to or above the web folder. */
  plugin?: string | undefined;
  inApp?: PluginFilesOptions['inApp'];
  /** For development: builds again after each change and calls this. */
  onRebuild?: ((error?: unknown) => void) | undefined;
}

export const WEB_FILE = 'plugin-web.json';

export function pluginIdAt(root: string): string {
  for (let folder = root; ; folder = dirname(folder)) {
    const file = join(folder, 'wrapt-plugin.json');
    if (existsSync(file)) {
      const { plugin } = JSON.parse(readFileSync(file, 'utf8')) as { plugin?: { id?: unknown } };
      if (typeof plugin?.id === 'string') return plugin.id;
    }
    if (folder === dirname(folder)) {
      throw new PluginBuildError(
        `No wrapt-plugin.json in or above ${root}. Name the plugin with --plugin.`,
      );
    }
  }
}

function config({ outDir, inApp }: PluginBuildOptions, root: string, plugin: string): InlineConfig {
  return {
    configFile: false,
    root,
    base: './',
    publicDir: false,
    logLevel: 'warn',
    plugins: [pluginFiles({ root, mark: markOf(plugin), inApp })],
    // The parts of a module that serve only the build with every plugin, or only the one without.
    ...(inApp ? { define: { __WRAPT_CORE__: 'false' } } : {}),
    oxc: { jsx: { runtime: 'automatic', importSource: JSX_SOURCE, development: false } },
    build: {
      outDir,
      emptyOutDir: true,
      cssCodeSplit: false,
      modulePreload: { polyfill: false },
      license: { fileName: 'THIRD_PARTY_NOTICES.md' },
      rolldownOptions: {
        input: ENTRY,
        preserveEntrySignatures: 'exports-only',
        output: {
          entryFileNames: 'entry-[hash].js',
          chunkFileNames: '[name]-[hash].js',
          assetFileNames: '[name]-[hash][extname]',
        },
      },
    },
  };
}

type Output = (Rolldown.OutputChunk | Rolldown.OutputAsset)[];

/** The modules in the entry file, read by running it in a process of its own. */
function readModules(entry: string): Promise<PluginWebModule[]> {
  const extension = import.meta.url.endsWith('.ts') ? 'ts' : 'js';
  const script = fileURLToPath(new URL(`./read-modules.${extension}`, import.meta.url));
  return new Promise((done, fail) => {
    const child = spawn(process.execPath, [script, entry], { stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '';
    let errors = '';
    child.stdout.setEncoding('utf8').on('data', (text: string) => (out += text));
    child.stderr.setEncoding('utf8').on('data', (text: string) => (errors += text));
    child.on('error', fail);
    child.on('close', (code) => {
      if (code === 0) {
        done(JSON.parse(out) as PluginWebModule[]);
        return;
      }
      fail(
        new PluginBuildError(
          `The manifest cannot be read without a page: it must not use the page while it loads.\n${errors}`,
        ),
      );
    });
  });
}

async function describe(output: Output, outDir: string): Promise<PluginWebFile> {
  const chunks = output.filter((file) => file.type === 'chunk');
  const missing = chunks.flatMap((chunk) =>
    missingNames(parseSync(chunk.fileName, chunk.code).program),
  );
  if (missing.length > 0) {
    throw new PluginBuildError(`The SDK does not have:\n  ${[...new Set(missing)].join('\n  ')}`);
  }
  const entry = chunks.find((chunk) => chunk.isEntry);
  if (!entry) throw new PluginBuildError('The build has no entry file.');
  // What the entry file loads at once, so that the page can ask for all of it together.
  const preload = new Set<string>();
  const visit = (chunk: Rolldown.OutputChunk) => {
    for (const name of chunk.imports) {
      const next = chunks.find((other) => other.fileName === name);
      if (!next || preload.has(name)) continue;
      preload.add(name);
      visit(next);
    }
  };
  visit(entry);
  return {
    sdk: SDK_VERSION,
    entry: entry.fileName,
    preload: [...preload],
    styles: output.map((file) => file.fileName).filter((name) => name.endsWith('.css')),
    modules: await readModules(join(outDir, entry.fileName)),
  };
}

export async function buildPluginWeb(options: PluginBuildOptions): Promise<PluginWebFile> {
  const root = resolve(options.root);
  const outDir = resolve(options.outDir);
  const plugin = options.plugin ?? pluginIdAt(root);
  const result = await viteBuild(config({ ...options, outDir }, root, plugin));
  const { output } = (Array.isArray(result) ? result[0] : result) as { output: Output };
  const web = await describe(output, outDir);
  writeFileSync(join(outDir, WEB_FILE), `${JSON.stringify(web, null, 2)}\n`);
  return web;
}
