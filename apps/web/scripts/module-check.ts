import { existsSync, mkdirSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import { dirname, join, relative, resolve } from 'node:path';
import { gzipSync } from 'node:zlib';
import ts from 'typescript';
import { moduleWebDir } from './web-paths.ts';
import {
  build,
  createServer,
  loadConfigFromFile,
  type InlineConfig,
  type Plugin,
  type PluginOption,
} from 'vite';

/**
 * `pnpm module-check [id] [--index <file>]` (ADR-0021 section 4.6, ADR-0020 "Conformance"):
 * the build-time rules a module manifest must keep. The checks are plain functions over a
 * manifest object or a directory, so tests run them on fixture apps.
 */

export type Rule = 'size' | 'refs' | 'routes' | 'inbox' | 'load';

export interface Failure {
  module: string;
  rule: Rule;
  message: string;
}

/** The slice of a manifest the checks read; structural so this script stays off `src/` types. */
export interface ManifestLike {
  id: string;
  refs?: readonly { prefix: string; kind: string; Peek?: unknown; HoverCard?: unknown }[];
  search?: Readonly<Record<string, unknown>>;
  inbox?: Readonly<Record<string, unknown>>;
  proposals?: Readonly<Record<string, unknown>>;
}

/** 1 KB = 1000 bytes, as budgets.json. */
export const MANIFEST_BUDGET_BYTES = 3000;

/** The failures that block: every rule except `size`, which is reported only (owner rule 2026-10-25). */
export const blockingFailures = (failures: readonly Failure[]): Failure[] =>
  failures.filter((f) => f.rule !== 'size');
const LIMIT_KB = (MANIFEST_BUDGET_BYTES / 1000).toString();

const modulesIndex = '/src/modules/index.ts';

/** Refs: every spec has Peek, HoverCard and a search row for its kind. */
export function checkRefs(m: ManifestLike): Failure[] {
  const failures: Failure[] = [];
  const fail = (message: string) => failures.push({ module: m.id, rule: 'refs', message });
  for (const ref of m.refs ?? []) {
    if (!ref.Peek) fail(`ref "${ref.prefix}" has no Peek`);
    if (!ref.HoverCard) fail(`ref "${ref.prefix}" has no HoverCard`);
    if (!m.search || !Object.hasOwn(m.search, ref.kind)) {
      fail(`ref "${ref.prefix}" has no search row for kind "${ref.kind}"`);
    }
  }
  return failures;
}

/** Inbox renderer keys are `<module>.<type>`. */
export function checkInbox(m: ManifestLike): Failure[] {
  const format = new RegExp(`^${m.id}\\.[a-z][a-z0-9_]*$`);
  return Object.keys(m.inbox ?? {})
    .filter((key) => !format.test(key))
    .map((key) => ({
      module: m.id,
      rule: 'inbox' as const,
      message: `inbox key "${key}" must match ${format.source}`,
    }));
}

function listRouteFiles(dir: string): string[] {
  if (!existsSync(dir)) return [];
  const out: string[] = [];
  for (const entry of readdirSync(dir, { withFileTypes: true })) {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) out.push(...listRouteFiles(path));
    else if (/\.tsx?$/.test(entry.name) && !/\.(test|gen)\.tsx?$/.test(entry.name)) out.push(path);
  }
  return out.sort();
}

function hasValidateSearch(file: string): boolean | 'no-route' {
  const source = ts.createSourceFile(
    file,
    readFileSync(file, 'utf8'),
    ts.ScriptTarget.Latest,
    true,
  );
  let found: boolean | 'no-route' = 'no-route';
  const visit = (node: ts.Node): void => {
    // createFileRoute('/path')({ ...options })
    if (
      ts.isCallExpression(node) &&
      ts.isCallExpression(node.expression) &&
      ts.isIdentifier(node.expression.expression) &&
      node.expression.expression.text === 'createFileRoute'
    ) {
      const options = node.arguments[0];
      const has =
        options !== undefined &&
        ts.isObjectLiteralExpression(options) &&
        options.properties.some(
          (p) =>
            p.name !== undefined && ts.isIdentifier(p.name) && p.name.text === 'validateSearch',
        );
      found = found === true ? true : has;
    }
    ts.forEachChild(node, visit);
  };
  visit(source);
  return found;
}

/** Routes: every route file under `routes/` passes `validateSearch` to `createFileRoute`. */
export function checkRoutes(moduleId: string, routesDir: string, root: string): Failure[] {
  const failures: Failure[] = [];
  for (const file of listRouteFiles(routesDir)) {
    const rel = relative(root, file);
    const result = hasValidateSearch(file);
    if (result === 'no-route') {
      failures.push({
        module: moduleId,
        rule: 'routes',
        message: `${rel} has no createFileRoute(...)({...}) call`,
      });
    } else if (!result) {
      failures.push({
        module: moduleId,
        rule: 'routes',
        message: `${rel} passes no validateSearch to createFileRoute`,
      });
    }
  }
  return failures;
}

/** Keeps every bare, `@/` and dynamic import out of the bundle. */
function externalImports(): Plugin {
  return {
    name: 'module-check:external-imports',
    enforce: 'pre',
    resolveId: (source, _importer, options) =>
      options.kind === 'dynamic-import' ? { id: source, external: true } : null,
  };
}

/** Gzip size in bytes of the module's manifest built alone. */
export async function manifestSize(
  root: string,
  moduleId: string,
  pluginsDir?: string,
): Promise<number> {
  const dir = moduleWebDir(root, moduleId, pluginsDir) ?? join(root, 'src', 'modules', moduleId);
  const entry = join(dir, 'manifest.ts');
  const config: InlineConfig = {
    root,
    configFile: false,
    logLevel: 'silent',
    oxc: { jsx: { runtime: 'automatic' } },
    plugins: [externalImports()],
    build: {
      write: false,
      minify: true,
      lib: { entry, formats: ['es'], fileName: 'manifest' },
      rolldownOptions: {
        external: (id) => /^[^./]/.test(id) && !id.startsWith(root),
      },
    },
  };
  const output = await build(config);
  const results = Array.isArray(output) ? output : [output];
  let code = '';
  for (const result of results) {
    if (!('output' in result)) continue;
    for (const chunk of result.output) {
      if (chunk.type === 'chunk' && chunk.isEntry) code = chunk.code;
    }
  }
  return gzipSync(code, { level: 9 }).length;
}

async function checkSize(
  root: string,
  moduleId: string,
  pluginsDir?: string,
): Promise<{ size: number; failures: Failure[] }> {
  const size = await manifestSize(root, moduleId, pluginsDir);
  const failures: Failure[] =
    size > MANIFEST_BUDGET_BYTES
      ? [
          {
            module: moduleId,
            rule: 'size',
            message: `manifest.ts is ${(size / 1000).toFixed(1)} KB gzip, over the ${LIMIT_KB} KB limit; move code behind lazy()`,
          },
        ]
      : [];
  return { size, failures };
}

export interface ModuleIndex {
  modules: {
    id: string;
    prefixes: string[];
    inbox: { type: string; renderer: true }[];
    proposals: { kind: string; renderer: true }[];
  }[];
}

/** The manifest index consumed by the ref and inbox registries (ADR-0090). */
export function buildIndex(manifests: readonly ManifestLike[]): ModuleIndex {
  return {
    modules: manifests.map((m) => ({
      id: m.id,
      prefixes: (m.refs ?? []).map((r) => r.prefix),
      inbox: Object.keys(m.inbox ?? {})
        .sort()
        .map((type) => ({ type, renderer: true as const })),
      proposals: Object.keys(m.proposals ?? {})
        .sort()
        .map((kind) => ({ kind, renderer: true as const })),
    })),
  };
}

function flattenPlugins(option: PluginOption): PluginOption[] {
  if (Array.isArray(option)) return option.flatMap((o) => flattenPlugins(o));
  return option ? [option] : [];
}

/** The app's own Vite config without the route generator, which would rewrite generated files. */
async function serverConfig(root: string): Promise<InlineConfig> {
  const configFile = join(root, 'vite.config.ts');
  const base: InlineConfig = {
    root,
    appType: 'custom',
    logLevel: 'silent',
    server: { middlewareMode: true, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true },
  };
  if (!existsSync(configFile)) return { ...base, configFile: false };
  const loaded = await loadConfigFromFile({ command: 'serve', mode: 'development' }, configFile);
  const config = loaded?.config ?? {};
  const plugins = flattenPlugins(config.plugins ?? []).filter(
    (p) => !(p && typeof p === 'object' && 'name' in p && p.name.startsWith('tanstack')),
  );
  return {
    ...base,
    configFile: false,
    plugins,
    ...(config.resolve ? { resolve: config.resolve } : {}),
    ...(config.define ? { define: config.define } : {}),
  };
}

export interface RunOptions {
  /** Check this module only. */
  only?: string;
  /** Write the manifest index here. */
  indexFile?: string;
  /** Where plugin web folders (`<id>/web`) live; default `<repo>/plugins`. */
  pluginsDir?: string;
}

export interface RunResult {
  failures: Failure[];
  /** Ids of the modules checked, in registration order. */
  checked: string[];
  /** Gzip bytes of each checked module's manifest. */
  sizes: Record<string, number>;
}

/** Loads the manifests of the app at `root` and runs every check. */
export async function runModuleCheck(root: string, options: RunOptions = {}): Promise<RunResult> {
  const server = await createServer(await serverConfig(root));
  try {
    const loaded = (await server.ssrLoadModule(modulesIndex)) as { modules?: ManifestLike[] };
    const all = loaded.modules;
    if (!Array.isArray(all)) throw new Error(`${modulesIndex} does not export a "modules" array`);
    const selected = options.only === undefined ? all : all.filter((m) => m.id === options.only);
    if (options.only !== undefined && selected.length === 0) {
      throw new Error(`no module "${options.only}" in ${modulesIndex}`);
    }
    const failures: Failure[] = [];
    const sizes: Record<string, number> = {};
    for (const m of selected) {
      const size = await checkSize(root, m.id, options.pluginsDir);
      const dir =
        moduleWebDir(root, m.id, options.pluginsDir) ?? join(root, 'src', 'modules', m.id);
      sizes[m.id] = size.size;
      failures.push(
        ...size.failures,
        ...checkRefs(m),
        ...checkRoutes(m.id, join(dir, 'routes'), root),
        ...checkInbox(m),
      );
    }
    if (options.indexFile !== undefined) {
      mkdirSync(dirname(options.indexFile), { recursive: true });
      writeFileSync(options.indexFile, `${JSON.stringify(buildIndex(all), null, 2)}\n`);
    }
    return { failures, checked: selected.map((m) => m.id), sizes };
  } finally {
    await server.close();
  }
}

/** CLI entry. Returns the exit code. */
export async function main(argv: readonly string[], root: string): Promise<number> {
  const options: RunOptions = {};
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i] ?? '';
    if (arg === '--index') {
      const file = argv[++i];
      if (file === undefined) {
        console.error('module-check: --index needs a file');
        return 1;
      }
      options.indexFile = resolve(file);
    } else if (arg.startsWith('-')) {
      console.error(`module-check: unknown option ${arg}`);
      return 1;
    } else {
      options.only = arg;
    }
  }
  try {
    const result = await runModuleCheck(root, options);
    // A manifest over its size limit is reported, never blocking (owner rule 2026-10-25: no size gates).
    for (const f of result.failures) {
      if (f.rule === 'size')
        console.warn(`module-check: ${f.module}: size (not blocking): ${f.message}`);
      else console.error(`module-check: ${f.module}: ${f.rule}: ${f.message}`);
    }
    if (blockingFailures(result.failures).length > 0) return 1;
    for (const id of result.checked) {
      const kb = ((result.sizes[id] ?? 0) / 1000).toFixed(2);
      console.log(`module-check: ${id} ok (manifest ${kb} KB gzip of ${LIMIT_KB})`);
    }
    return 0;
  } catch (error) {
    console.error(`module-check: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
}

if (import.meta.main) {
  process.exitCode = await main(process.argv.slice(2), resolve(import.meta.dirname, '..'));
}
