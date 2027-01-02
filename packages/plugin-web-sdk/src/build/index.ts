/**
 * Turns the web folder of a plugin into the \`web/\` part of its package: the entry file, the parts
 * it loads later, the style sheet, and \`plugin-web.json\`, which tells Wrapt about them.
 */
import { spawn } from 'node:child_process';
import { existsSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { build as viteBuild, parseSync, type InlineConfig, type Rolldown } from 'vite';
import {
  SDK_VERSION,
  type InstalledPluginWeb,
  type PluginWebFile,
  type PluginWebModule,
} from '../host.ts';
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
  takes?: PluginFilesOptions['takes'];
}

export const WEB_FILE = 'plugin-web.json';

export interface PluginDescription {
  id: string;
  name: string;
  version: string;
}

/**
 * What `wrapt-plugin.json` says about the plugin: it is in or above the web folder, or in
 * `package/` next to it, the folder that `wrapt plugin pack` takes.
 */
export function describedAt(root: string): PluginDescription {
  for (let folder = resolve(root); ; folder = dirname(folder)) {
    const file = ['wrapt-plugin.json', 'package/wrapt-plugin.json']
      .map((name) => join(folder, name))
      .find((path) => existsSync(path));
    if (file !== undefined) {
      const { plugin } = JSON.parse(readFileSync(file, 'utf8')) as {
        plugin?: Partial<PluginDescription>;
      };
      if (typeof plugin?.id === 'string') {
        return {
          id: plugin.id,
          name: plugin.name ?? plugin.id,
          version: plugin.version ?? '0.0.0',
        };
      }
    }
    if (folder === dirname(folder)) {
      throw new PluginBuildError(
        `There is no wrapt-plugin.json in ${root}, above it or in package/ next to it.`,
      );
    }
  }
}

/** What the start data says of a plugin whose files are at `/plugins/<id>/<version>/`. */
export function servedAs(plugin: PluginDescription, web: PluginWebFile): InstalledPluginWeb {
  const at = (file: string) => `/plugins/${plugin.id}/${plugin.version}/${file}`;
  return {
    ...plugin,
    web: { ...web, entry: at(web.entry), preload: web.preload.map(at), styles: web.styles.map(at) },
  };
}

/** Runs a script of this package or of a library in a process of its own. */
function run(
  args: readonly string[],
  cwd?: string,
): Promise<{ code: number; out: string; errors: string }> {
  return new Promise((done, fail) => {
    const child = spawn(process.execPath, args, { cwd, stdio: ['ignore', 'pipe', 'pipe'] });
    let out = '';
    let errors = '';
    child.stdout.setEncoding('utf8').on('data', (text: string) => (out += text));
    child.stderr.setEncoding('utf8').on('data', (text: string) => (errors += text));
    child.on('error', fail);
    child.on('close', (code) => {
      done({ code: code ?? 1, out, errors });
    });
  });
}

/** Checks the types of a plugin's web folder with its own `tsconfig.json`. */
export async function checkTypes(root: string): Promise<void> {
  if (!existsSync(join(root, 'tsconfig.json'))) {
    throw new PluginBuildError(
      `${root} has no tsconfig.json. Its first line is: "extends": "@wrapt/plugin-web-sdk/tsconfig.plugin.json"`,
    );
  }
  const tsc = createRequire(import.meta.url).resolve('typescript/bin/tsc');
  const { code, out } = await run([tsc, '--noEmit', '--pretty', 'false', '-p', root], root);
  if (code !== 0) throw new PluginBuildError(out.trimEnd());
}

function config(
  { outDir, inApp, takes }: PluginBuildOptions,
  root: string,
  plugin: string,
): InlineConfig {
  return {
    configFile: false,
    root,
    base: './',
    publicDir: false,
    logLevel: 'warn',
    plugins: [pluginFiles({ root, mark: markOf(plugin), inApp, takes })],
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
        // "use client" in a library says nothing about a page.
        onLog: (level, log, handle) => {
          if (log.code !== 'MODULE_LEVEL_DIRECTIVE') handle(level, log);
        },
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
async function readModules(entry: string): Promise<PluginWebModule[]> {
  const extension = import.meta.url.endsWith('.ts') ? 'ts' : 'js';
  const script = fileURLToPath(new URL(`./read-modules.${extension}`, import.meta.url));
  const { code, out, errors } = await run([script, entry]);
  if (code === 0) return JSON.parse(out) as PluginWebModule[];
  throw new PluginBuildError(
    `The manifest cannot be read without a page: it must not use the page while it loads.\n${errors}`,
  );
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
  // The bundler names files by their real place, and the checks compare with it.
  const root = realpathSync(options.root);
  const outDir = resolve(options.outDir);
  const plugin = options.plugin ?? describedAt(root).id;
  const result = await viteBuild(config({ ...options, outDir }, root, plugin));
  const { output } = (Array.isArray(result) ? result[0] : result) as { output: Output };
  const web = await describe(output, outDir);
  writeFileSync(join(outDir, WEB_FILE), `${JSON.stringify(web, null, 2)}\n`);
  return web;
}
