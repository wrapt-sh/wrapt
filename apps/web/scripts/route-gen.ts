import { execFileSync } from 'node:child_process';
import {
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { basename, dirname, join, relative, resolve, sep } from 'node:path';
import { Generator, getConfig } from '@tanstack/router-generator';
import ts from 'typescript';
import { coreRouterGeneratorOptions, routerGeneratorOptions } from '../router-generator.config.ts';
import { CORE_DIR, defaultLockFile, defaultPluginsDir } from './web-paths.ts';

/** A module mount derived from the exported `modules` array. */
export interface ModuleMount {
  /** Directory name under src/modules; equals the manifest id. */
  dir: string;
  id: string;
  basePath: string;
  /** The routes directory, relative to `src/routes` (`../modules/<dir>/routes` for first-party). */
  routes: string;
}

export class RouteGenError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'RouteGenError';
  }
}

const MOUNTS_REL = 'src/routes/module-mounts.gen.ts';
const TREE_REL = 'src/routeTree.gen.ts';
const INDEX_REL = 'src/modules/index.ts';
const PLUGINS_REL = 'src/shell/plugins/first-party.gen.ts';
/** `./<dir>/manifest` (first-party) or `<relative path>/plugins/<id>/web/manifest` (plugin web folder). */
const MANIFEST_IMPORT = /^(?:\.\/([^/]+)|(?:\.\.\/)+plugins\/([^/]+)\/web)\/manifest(?:\.ts)?$/;

function parse(file: string): ts.SourceFile {
  if (!existsSync(file)) throw new RouteGenError(`File not found: ${file}`);
  return ts.createSourceFile(file, readFileSync(file, 'utf8'), ts.ScriptTarget.Latest, true);
}

const posix = (path: string): string => path.split(sep).join('/');
/** A relative import: `loops/manifest` becomes `./loops/manifest`, `../x` stays. */
const dotted = (path: string): string => (path.startsWith('.') ? path : `./${path}`);

/** The manifest a `modules` entry points at. */
interface ListedModule {
  /** `<dir>` of `./<dir>/manifest`, or the plugin id of `.../plugins/<id>/web/manifest`. */
  dir: string;
  manifestFile: string;
}

function unwrap(expr: ts.Expression): ts.Expression {
  let current = expr;
  while (
    ts.isAsExpression(current) ||
    ts.isSatisfiesExpression(current) ||
    ts.isParenthesizedExpression(current) ||
    ts.isTypeAssertionExpression(current)
  ) {
    current = current.expression;
  }
  return current;
}

function stringLiteral(node: ts.Expression | undefined): string | undefined {
  if (node && (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node))) {
    return node.text;
  }
  return undefined;
}

/** Steps 1-3 of the plan: the manifests listed in `modules`, in array order. */
function listedModules(indexFile: string): ListedModule[] {
  const source = parse(indexFile);
  const where = (n: ts.Node) =>
    `${indexFile}:${(source.getLineAndCharacterOfPosition(n.getStart()).line + 1).toString()}`;

  const defaultImports = new Map<string, ListedModule>(); // local name -> manifest
  const foreignImports = new Set<string>();
  let array: ts.ArrayLiteralExpression | undefined;

  for (const stmt of source.statements) {
    if (
      ts.isImportDeclaration(stmt) &&
      stmt.importClause &&
      stmt.importClause.phaseModifier !== ts.SyntaxKind.TypeKeyword
    ) {
      const spec = stringLiteral(stmt.moduleSpecifier);
      const defaultName = stmt.importClause.name?.text;
      const match = spec === undefined ? null : MANIFEST_IMPORT.exec(spec);
      const dir = match?.[1] ?? match?.[2];
      if (defaultName !== undefined && spec !== undefined && dir !== undefined) {
        const file = spec.endsWith('.ts') ? spec : `${spec}.ts`;
        defaultImports.set(defaultName, { dir, manifestFile: resolve(dirname(indexFile), file) });
      } else if (defaultName !== undefined) foreignImports.add(defaultName);
    }
    if (
      ts.isVariableStatement(stmt) &&
      stmt.modifiers?.some((m) => m.kind === ts.SyntaxKind.ExportKeyword)
    ) {
      for (const decl of stmt.declarationList.declarations) {
        if (ts.isIdentifier(decl.name) && decl.name.text === 'modules' && decl.initializer) {
          const init = unwrap(decl.initializer);
          if (!ts.isArrayLiteralExpression(init)) {
            throw new RouteGenError(
              `${where(decl)}: unsupported expression, \`modules\` must be an array literal`,
            );
          }
          array = init;
        }
      }
    }
  }
  if (!array) throw new RouteGenError(`${indexFile}: no \`export const modules = [...]\` found`);

  const listed: ListedModule[] = [];
  for (const el of array.elements) {
    if (!ts.isIdentifier(el)) {
      throw new RouteGenError(
        `${where(el)}: unsupported expression \`${el.getText()}\` in modules; list manifests imported as default imports from './<dir>/manifest'`,
      );
    }
    const entry = defaultImports.get(el.text);
    if (entry === undefined) {
      throw new RouteGenError(
        `${where(el)}: unsupported expression, \`${el.text}\` is not a default import from './<dir>/manifest' (or './<dir>/manifest.ts', or a plugin's plugins/<id>/web/manifest)`,
      );
    }
    listed.push(entry);
  }
  for (const [name, entry] of defaultImports) {
    if (!listed.includes(entry)) {
      throw new RouteGenError(
        `${indexFile}: manifest "${entry.dir}" (\`${name}\`) is imported but not registered in \`modules\``,
      );
    }
  }
  return listed;
}

/** Step 4: `id` and `basePath` literals of `src/modules/<dir>/manifest.ts`. */
function readManifest(file: string): { id: string; basePath: string } {
  const source = parse(file);
  for (const stmt of source.statements) {
    if (!ts.isExportAssignment(stmt) || stmt.isExportEquals === true) continue;
    const call = unwrap(stmt.expression);
    if (
      !ts.isCallExpression(call) ||
      !ts.isIdentifier(call.expression) ||
      call.expression.text !== 'defineModule'
    ) {
      continue;
    }
    const arg = call.arguments[0];
    if (!arg || !ts.isObjectLiteralExpression(arg)) {
      throw new RouteGenError(`${file}: defineModule must be called with an object literal`);
    }
    const read = (key: string): string => {
      const prop = arg.properties.find(
        (p): p is ts.PropertyAssignment =>
          ts.isPropertyAssignment(p) &&
          (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name)) &&
          p.name.text === key,
      );
      const value = stringLiteral(prop?.initializer);
      if (value === undefined) {
        throw new RouteGenError(`${file}: \`${key}\` must be a string literal`);
      }
      return value;
    };
    return { id: read('id'), basePath: read('basePath') };
  }
  throw new RouteGenError(`${file}: no \`export default defineModule({...})\` found`);
}

/** Steps 1-5: the module mounts of the tree at `root`, sorted by basePath. */
export function readModuleMounts(root: string): ModuleMount[] {
  return mountsOf(root, listedModules(join(root, INDEX_REL)));
}

/** The mounts of these manifests, sorted by basePath; their paths are relative to `src/routes`. */
function mountsOf(root: string, listed: readonly ListedModule[]): ModuleMount[] {
  const routesDir = join(root, 'src/routes');
  const mounts = listed.map(({ dir, manifestFile }) => {
    const { id, basePath } = readManifest(manifestFile);
    if (id !== dir) {
      throw new RouteGenError(`${manifestFile}: id "${id}" differs from directory "${dir}"`);
    }
    return {
      dir,
      id,
      basePath,
      routes: posix(relative(routesDir, join(dirname(manifestFile), 'routes'))),
    };
  });
  const seen = new Map<string, string>();
  for (const m of mounts) {
    const other = seen.get(m.basePath);
    if (other !== undefined) {
      throw new RouteGenError(
        `duplicate basePath "${m.basePath}" in modules "${other}" and "${m.id}"`,
      );
    }
    seen.set(m.basePath, m.id);
  }
  return mounts.sort((a, b) => (a.basePath < b.basePath ? -1 : a.basePath > b.basePath ? 1 : 0));
}

/** Step 6: the text of module-mounts.gen.ts. Paths are relative to src/routes. */
export function renderModuleMounts(
  mounts: readonly ModuleMount[],
  header = '// Generated by scripts/route-gen.ts from src/modules/index.ts. Do not edit; run `pnpm routes:gen`.',
): string {
  const body =
    mounts.length === 0
      ? '[]'
      : `[\n${mounts.map((m) => `  physical('${m.basePath}', '${m.routes}'),`).join('\n')}\n]`;
  return `${header}\nimport { physical } from '@tanstack/virtual-file-routes';\n\nexport const moduleMounts = ${body};\n`;
}

/** One plugin of `plugins.lock`; only the fields route-gen reads. */
export interface PluginLockEntry {
  id: string;
  /** The plugin's backend path, for example `crates/modules/ab`; its last segment names a first-party web dir. */
  path: string;
}

/** Reads `plugins.lock` (written by the plugins tooling, ADR-0115). Entries keep the lock order. */
export function readPluginLock(file: string): PluginLockEntry[] {
  if (!existsSync(file)) throw new RouteGenError(`File not found: ${file}`);
  let data: unknown;
  try {
    data = JSON.parse(readFileSync(file, 'utf8'));
  } catch (error) {
    throw new RouteGenError(
      `${file}: not valid JSON (${error instanceof Error ? error.message : String(error)})`,
    );
  }
  const plugins = (data as { plugins?: unknown } | null)?.plugins;
  if (!Array.isArray(plugins)) throw new RouteGenError(`${file}: no \`plugins\` array`);
  return plugins.map((entry: unknown, i) => {
    const { id, path } = (entry ?? {}) as { id?: unknown; path?: unknown };
    if (typeof id !== 'string' || typeof path !== 'string') {
      throw new RouteGenError(`${file}: plugins[${i.toString()}] needs a string id and path`);
    }
    return { id, path };
  });
}

/** What route-gen reads of a plugin's `wrapt-plugin.json`. */
export interface PluginManifest {
  id: string;
  name: string;
  /** Part of every Wrapt: the shell, Threads and Loops. */
  core: boolean;
  /** Ref prefixes of the plugin's entities (`T`). */
  prefixes: string[];
  /** The data classes its permissions name (`crm.pii`). */
  dataClasses: string[];
}

/** The `wrapt-plugin.json` of a lock entry; `path` is relative to the lock's folder. */
export function readPluginManifest(lockFile: string, entry: PluginLockEntry): PluginManifest {
  const file = join(dirname(lockFile), entry.path, 'wrapt-plugin.json');
  if (!existsSync(file)) throw new RouteGenError(`File not found: ${file}`);
  const { plugin, native, permissions } = JSON.parse(readFileSync(file, 'utf8')) as {
    plugin?: { id?: unknown; name?: unknown; core?: unknown };
    native?: { key_prefixes?: string[] };
    permissions?: { data_classes?: string[] };
  };
  if (plugin?.id !== entry.id) {
    throw new RouteGenError(`${file}: plugin.id differs from "${entry.id}" in plugins.lock`);
  }
  if (typeof plugin.name !== 'string' || typeof plugin.core !== 'boolean') {
    throw new RouteGenError(`${file}: plugin.name and plugin.core are needed`);
  }
  return {
    id: entry.id,
    name: plugin.name,
    core: plugin.core,
    prefixes: native?.key_prefixes ?? [],
    dataClasses: permissions?.data_classes ?? [],
  };
}

/** The lock entries whose manifest says `plugin.core`: what a Wrapt without plugins consists of. */
export const coreEntries = (lockFile: string): PluginLockEntry[] =>
  readPluginLock(lockFile).filter((entry) => readPluginManifest(lockFile, entry).core);

/**
 * The order the modules were presented in before the lock drove the list (PL2, review log 5):
 * frozen, so enabling or adding plugins never reorders the first-party modules. Plugins that are
 * not listed follow in lock order.
 */
export const PRESENTATION_ORDER: readonly string[] = [
  'tasks',
  'notes',
  'boards',
  'threads',
  'loops',
  'meetings',
  'web',
  'product',
  'revenue',
  'ab',
  'crm',
  'campaigns',
];

/** A plugin that has web code: where its manifest is. */
export interface WebModule {
  /** The module directory (`src/modules/<dir>`) or, for a plugin web folder, the plugin id. */
  dir: string;
  /** Absolute path of `manifest.ts`. */
  manifestFile: string;
  firstParty: boolean;
}

/**
 * The web manifests of the plugins in `lock`, in lock order. A plugin's web code is
 * `src/modules/<id>` or `src/modules/<last segment of its path>` (`ab-tests` lives in `ab`), else
 * `<pluginsDir>/<id>/web`; a plugin with neither has no web code and is skipped.
 */
export function resolveWebModules(
  root: string,
  lock: readonly PluginLockEntry[],
  pluginsDir: string,
): WebModule[] {
  const found: WebModule[] = [];
  for (const entry of lock) {
    let web: WebModule | undefined;
    for (const dir of new Set([entry.id, basename(entry.path)])) {
      const manifestFile = join(root, 'src/modules', dir, 'manifest.ts');
      if (existsSync(manifestFile)) {
        web = { dir, manifestFile, firstParty: true };
        break;
      }
    }
    if (!web) {
      const manifestFile = join(pluginsDir, entry.id, 'web', 'manifest.ts');
      if (existsSync(manifestFile)) web = { dir: entry.id, manifestFile, firstParty: false };
    }
    if (!web) continue;
    const { manifestFile } = web;
    if (found.some((m) => m.manifestFile === manifestFile)) {
      throw new RouteGenError(`plugin "${entry.id}" shares ${manifestFile} with an earlier plugin`);
    }
    found.push(web);
  }
  return found;
}

const RESERVED = new Set([
  'modules',
  'ModuleManifest',
  'default',
  'class',
  'new',
  'delete',
  'import',
  'export',
  'function',
  'var',
  'let',
  'const',
  'switch',
  'case',
  'if',
  'else',
  'for',
  'while',
  'do',
  'return',
  'this',
  'in',
  'void',
  'with',
  'yield',
  'await',
  'enum',
  'null',
  'true',
  'false',
  'static',
  'typeof',
  'instanceof',
  'try',
  'catch',
  'finally',
  'throw',
  'break',
  'continue',
  'super',
  'extends',
  'interface',
  'package',
  'private',
  'protected',
  'public',
]);

/** A valid, unused identifier for the default import of `dir` (`ab-tests` becomes `abTests`). */
function localName(dir: string, used: Set<string>): string {
  let base = dir
    .replace(/[^A-Za-z0-9]+([A-Za-z0-9])/g, (_match, c: string) => c.toUpperCase())
    .replace(/[^A-Za-z0-9]/g, '');
  if (!/^[A-Za-z]/.test(base)) base = `m${base}`;
  if (RESERVED.has(base)) base = `${base}Module`;
  let name = base;
  for (let n = 2; used.has(name); n++) name = `${base}${n.toString()}`;
  used.add(name);
  return name;
}

const INDEX_HEADER =
  '// Generated by scripts/route-gen.ts from plugins.lock. Do not edit; run `pnpm routes:gen`.';
const CORE_HEADER =
  '// Generated by scripts/route-gen.ts --core from plugins.lock. Not committed; run `pnpm routes:gen:core`.';

/**
 * The text of `src/modules/index.ts` for the web modules of the lock (formatted as Prettier
 * formats it, so the format check stays green). First-party modules keep `PRESENTATION_ORDER`;
 * everything else follows in lock order.
 */
export function renderModulesIndex(
  root: string,
  modules: readonly WebModule[],
  { dir = 'src/modules', header = INDEX_HEADER }: { dir?: string; header?: string } = {},
): string {
  const rank = (m: WebModule): number => {
    const i = m.firstParty ? PRESENTATION_ORDER.indexOf(m.dir) : -1;
    return i === -1 ? PRESENTATION_ORDER.length : i;
  };
  const ordered = [...modules].sort((a, b) => rank(a) - rank(b)); // stable: ties keep lock order
  const used = new Set<string>();
  const entries = ordered.map((m) => ({
    name: localName(m.dir, used),
    spec: dotted(posix(relative(join(root, dir), join(dirname(m.manifestFile), 'manifest')))),
    firstParty: m.firstParty,
  }));
  const bySpec = (a: { spec: string }, b: { spec: string }) =>
    a.spec < b.spec ? -1 : a.spec > b.spec ? 1 : 0;
  const imports = [
    ...entries.filter((e) => e.firstParty).sort(bySpec),
    ...entries.filter((e) => !e.firstParty).sort(bySpec),
  ].map((e) => `import ${e.name} from '${e.spec}';`);
  const names = entries.map((e) => e.name);
  const tail = '] as const satisfies readonly ModuleManifest[];';
  const oneLine = `export const modules = [${names.join(', ')}${tail}`;
  const declaration =
    oneLine.length <= 100
      ? oneLine
      : `export const modules = [\n${names.map((n) => `  ${n},`).join('\n')}\n${tail}`;
  return [
    header,
    "import type { ModuleManifest } from '@/shell/sdk';",
    ...imports,
    '',
    declaration,
    '',
  ].join('\n');
}

/**
 * The text of `src/shell/plugins/first-party.gen.ts`: the plugins that are not part of the core, so
 * that an old link to a page of one that is not installed can say so by name, and Admin > Grants
 * can leave out what only such a plugin uses.
 */
export function renderFirstParty(root: string, lockFile: string, pluginsDir: string): string {
  const rows = readPluginLock(lockFile).flatMap((entry) => {
    const { id, name, core, prefixes, dataClasses } = readPluginManifest(lockFile, entry);
    if (core) return [];
    const [web] = resolveWebModules(root, [entry], pluginsDir);
    const path = web ? readManifest(web.manifestFile).basePath : null;
    // An ads connector has no page, no refs and no data class: nothing asks for it by name.
    if (path === null && prefixes.length + dataClasses.length === 0) return [];
    return [{ id, name, path, prefixes, dataClasses }];
  });
  const list = (items: readonly string[]) => `[${items.map((i) => `'${i}'`).join(', ')}]`;
  const lines = rows.map((r) =>
    [
      '  {',
      `    id: '${r.id}',`,
      `    name: '${r.name.replaceAll("'", "\\'")}',`,
      `    path: ${r.path === null ? 'null' : `'${r.path}'`},`,
      `    prefixes: ${list(r.prefixes)},`,
      `    dataClasses: ${list(r.dataClasses)},`,
      '  },',
    ].join('\n'),
  );
  return `${INDEX_HEADER}
import type { FirstPartyPlugin } from './first-party';

export const FIRST_PARTY_PLUGINS: readonly FirstPartyPlugin[] = [
${lines.join('\n')}
];
`;
}

/** Where `generate` and `check` find the lock and the plugin folders; defaults to `<repo>/plugins.lock` and `<repo>/plugins`. */
export interface LockOptions {
  lockFile?: string;
  pluginsDir?: string;
}

/** The expected `src/modules/index.ts`, or `undefined` when there is no lock (a fixture tree). */
function expectedIndex(root: string, options: LockOptions): string | undefined {
  const lockFile = options.lockFile ?? defaultLockFile(root);
  if (!existsSync(lockFile)) return undefined;
  const pluginsDir = options.pluginsDir ?? defaultPluginsDir(root);
  return renderModulesIndex(root, resolveWebModules(root, readPluginLock(lockFile), pluginsDir));
}

/** The expected `first-party.gen.ts`, or `undefined` for a tree without it (a fixture tree). */
function expectedFirstParty(root: string, options: LockOptions): string | undefined {
  const lockFile = options.lockFile ?? defaultLockFile(root);
  if (!existsSync(lockFile) || !existsSync(dirname(join(root, PLUGINS_REL)))) return undefined;
  return renderFirstParty(root, lockFile, options.pluginsDir ?? defaultPluginsDir(root));
}

async function runGenerator(
  root: string,
  generatedRouteTree: string,
  tmpDir: string,
  options:
    typeof routerGeneratorOptions | typeof coreRouterGeneratorOptions = routerGeneratorOptions,
): Promise<void> {
  const config = getConfig({ ...options, generatedRouteTree, tmpDir, disableLogging: true }, root);
  await new Generator({ config, root }).run();
}

function scratch(root: string): string {
  const base = join(root, 'node_modules/.tmp');
  mkdirSync(base, { recursive: true });
  return mkdtempSync(join(base, 'route-gen-'));
}

/** Writes src/modules/index.ts (when there is a lock), module-mounts.gen.ts and routeTree.gen.ts. */
export async function generate(root: string, options: LockOptions = {}): Promise<void> {
  const index = expectedIndex(root, options);
  if (index !== undefined) writeFileSync(join(root, INDEX_REL), index);
  const firstParty = expectedFirstParty(root, options);
  if (firstParty !== undefined) writeFileSync(join(root, PLUGINS_REL), firstParty);
  const mountsFile = join(root, MOUNTS_REL);
  writeFileSync(mountsFile, renderModuleMounts(readModuleMounts(root)));
  const tmp = scratch(root);
  try {
    await runGenerator(root, join(root, TREE_REL), tmp);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

/**
 * Writes the four files of a Wrapt without plugins into `.core/`: the module list, the mounts, the
 * route config and the route tree, from the plugins whose manifest says `core`. `vite.config.ts`
 * and `tsconfig.core.json` use them in place of the committed ones, which stay as they are.
 */
export async function generateCore(root: string, options: LockOptions = {}): Promise<void> {
  const lockFile = options.lockFile ?? defaultLockFile(root);
  const pluginsDir = options.pluginsDir ?? defaultPluginsDir(root);
  const modules = resolveWebModules(root, coreEntries(lockFile), pluginsDir);
  // Only what changed: a test run and a build may do this at the same time.
  const write = (name: string, text: string) => {
    const file = join(root, CORE_DIR, name);
    if (!existsSync(file) || readFileSync(file, 'utf8') !== text) writeFileSync(file, text);
  };
  mkdirSync(join(root, CORE_DIR), { recursive: true });
  write(
    'modules.gen.ts',
    renderModulesIndex(root, modules, { dir: CORE_DIR, header: CORE_HEADER }),
  );
  write('module-mounts.gen.ts', renderModuleMounts(mountsOf(root, modules), CORE_HEADER));
  write(
    'route-config.gen.ts',
    [
      CORE_HEADER,
      "import { routeConfig } from '../src/routes/route-config';",
      "import { moduleMounts } from './module-mounts.gen';",
      '',
      'export default routeConfig(moduleMounts);',
      '',
    ].join('\n'),
  );
  const tmp = scratch(root);
  try {
    const tree = join(root, coreRouterGeneratorOptions.generatedRouteTree);
    await runGenerator(root, tree, tmp, coreRouterGeneratorOptions);
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
}

function isTracked(root: string, rel: string): boolean {
  try {
    execFileSync('git', ['ls-files', '--error-unmatch', rel], { cwd: root, stdio: 'ignore' });
    return true;
  } catch {
    return false;
  }
}

/**
 * Copies `from` to `to`, following every symlink, so the copy holds only regular files and a
 * write into it can never reach a file outside it. A dangling link or a link loop throws.
 * A directory whose real path is, or contains, a directory on the current path is a loop, and so
 * is any directory that is, or lies inside, `scratchReal` (the copy's own destination).
 */
function copyTree(
  from: string,
  to: string,
  scratchReal: string,
  ancestors: readonly string[] = [],
): void {
  const real = realpathSync(from); // throws ENOENT on a dangling link
  // `real` may be the filesystem root, which already ends in the separator.
  const inside = real.endsWith(sep) ? real : real + sep;
  const isLoop =
    ancestors.some((ancestor) => ancestor === real || ancestor.startsWith(inside)) ||
    real === scratchReal ||
    real.startsWith(scratchReal + sep);
  if (isLoop) throw new Error(`symlink loop at ${from}`);
  mkdirSync(to, { recursive: true });
  for (const entry of readdirSync(from)) {
    const source = join(from, entry);
    const target = join(to, entry);
    if (statSync(source).isDirectory()) copyTree(source, target, scratchReal, [...ancestors, real]);
    else copyFileSync(source, target);
  }
}

/** Every file under `dir`, as paths relative to `dir`. */
function listFiles(dir: string, sub = ''): string[] {
  return readdirSync(join(dir, sub), { withFileTypes: true }).flatMap((entry) => {
    const rel = join(sub, entry.name);
    const isDir =
      entry.isDirectory() || (entry.isSymbolicLink() && statSync(join(dir, rel)).isDirectory());
    return isDir ? listFiles(dir, rel) : [rel];
  });
}

/**
 * Why `original` and `copy` differ, or undefined when both exist with equal content.
 * `original` is the committed file, `copy` the generator's output.
 */
export function compareFile(original: string, copy: string): string | undefined {
  const hasOriginal = existsSync(original);
  const hasCopy = existsSync(copy);
  if (hasOriginal && !hasCopy) return 'missing from the generated copy';
  if (!hasOriginal && hasCopy) return 'only in the generated copy';
  if (!hasOriginal) return undefined;
  return readFileSync(original, 'utf8') === readFileSync(copy, 'utf8')
    ? undefined
    : 'out of date with the route tree';
}

const sameFile = (a: string, b: string) => compareFile(a, b) === undefined;

/** The ids of the plugins that have a `web` folder under `pluginsDir`; none when it is missing. */
function pluginsWithWeb(pluginsDir: string): string[] {
  if (!existsSync(pluginsDir)) return [];
  return readdirSync(pluginsDir).filter((id) => existsSync(join(pluginsDir, id, 'web')));
}

/** `<id>/web/<file>` of every plugin web file under `pluginsDir`. */
function pluginWebFiles(pluginsDir: string): string[] {
  return pluginsWithWeb(pluginsDir).flatMap((id) =>
    listFiles(join(pluginsDir, id, 'web')).map((f) => join(id, 'web', f)),
  );
}

/**
 * Runs the generator on a copy of `src/` (the real tree is never written) and compares the copy
 * with the committed files. Returns one message per problem; an empty array means up to date.
 * With a lock, `src/modules/index.ts` is compared with the list the lock produces.
 */
export async function check(
  root: string,
  options: { requireTracked?: boolean } & LockOptions = {},
): Promise<string[]> {
  const requireTracked = options.requireTracked ?? true;
  const problems: string[] = [];
  const tmp = scratch(root);
  try {
    const indexFile = join(root, INDEX_REL);
    const expectedIdx = expectedIndex(root, options);
    if (expectedIdx !== undefined) {
      if (!existsSync(indexFile)) problems.push(`${INDEX_REL} is missing`);
      else if (readFileSync(indexFile, 'utf8') !== expectedIdx)
        problems.push(`${INDEX_REL} is stale`);
    }

    const expectedPlugins = expectedFirstParty(root, options);
    if (expectedPlugins !== undefined) {
      const file = join(root, PLUGINS_REL);
      if (!existsSync(file)) problems.push(`${PLUGINS_REL} is missing`);
      else if (readFileSync(file, 'utf8') !== expectedPlugins)
        problems.push(`${PLUGINS_REL} is stale`);
    }

    // The copy mirrors the layout of the repository (the web app and the plugins folder keep
    // their relative positions), so the generated tree's imports equal the real ones.
    const webCopy = join(tmp, 'apps', 'web');
    const pluginsDir = options.pluginsDir ?? defaultPluginsDir(root);
    const pluginsCopy = resolve(webCopy, relative(root, pluginsDir));
    if (!pluginsCopy.startsWith(tmp + sep)) {
      throw new RouteGenError(`${pluginsDir} is too far from ${root} to copy`);
    }
    // Symlinks are followed (fs.cpSync's `dereference` leaves nested links in place on Node 24),
    // so the scratch tree holds only regular files and the generator can never write through a
    // link to a file outside it; a dangling link makes the copy throw.
    const scratchReal = realpathSync(tmp);
    copyTree(join(root, 'src'), join(webCopy, 'src'), scratchReal);
    for (const id of pluginsWithWeb(pluginsDir)) {
      copyTree(join(pluginsDir, id, 'web'), join(pluginsCopy, id, 'web'), scratchReal);
    }
    if (expectedIdx !== undefined) writeFileSync(join(webCopy, INDEX_REL), expectedIdx);

    const expectedMounts = renderModuleMounts(readModuleMounts(webCopy));
    const mountsFile = join(root, MOUNTS_REL);
    const treeFile = join(root, TREE_REL);

    if (!existsSync(mountsFile)) problems.push(`${MOUNTS_REL} is missing`);
    else if (readFileSync(mountsFile, 'utf8') !== expectedMounts)
      problems.push(`${MOUNTS_REL} is stale`);

    writeFileSync(join(webCopy, MOUNTS_REL), expectedMounts);
    await runGenerator(webCopy, join(webCopy, TREE_REL), join(webCopy, '.generator-tmp'));

    if (!existsSync(treeFile)) problems.push(`${TREE_REL} is missing`);
    else if (!sameFile(treeFile, join(webCopy, TREE_REL))) problems.push(`${TREE_REL} is stale`);

    // The generator rewrites route files whose createFileRoute path is wrong; report each. Both
    // trees are walked so a file present in only one of them is not missed.
    const skipped = new Set([
      TREE_REL,
      MOUNTS_REL,
      ...(expectedIdx === undefined ? [] : [INDEX_REL]),
    ]);
    const relFiles = new Set([
      ...listFiles(join(root, 'src')).map((f) => join('src', f)),
      ...listFiles(join(webCopy, 'src')).map((f) => join('src', f)),
    ]);
    for (const rel of [...relFiles].sort()) {
      if (skipped.has(rel)) continue;
      const reason = compareFile(join(root, rel), join(webCopy, rel));
      if (reason === 'out of date with the route tree') {
        problems.push(
          `route file ${rel} is out of date with the route tree (run pnpm --filter web routes:gen)`,
        );
      } else if (reason) {
        problems.push(`route file ${rel} is ${reason}`);
      }
    }
    const pluginFiles = new Set([...pluginWebFiles(pluginsDir), ...pluginWebFiles(pluginsCopy)]);
    for (const rel of [...pluginFiles].sort()) {
      const reason = compareFile(join(pluginsDir, rel), join(pluginsCopy, rel));
      if (reason === 'out of date with the route tree') {
        problems.push(
          `route file plugins/${rel} is out of date with the route tree (run pnpm --filter web routes:gen)`,
        );
      } else if (reason) {
        problems.push(`route file plugins/${rel} is ${reason}`);
      }
    }

    if (requireTracked) {
      const tracked = [
        MOUNTS_REL,
        TREE_REL,
        ...(expectedIdx === undefined ? [] : [INDEX_REL]),
        ...(expectedPlugins === undefined ? [] : [PLUGINS_REL]),
      ];
      for (const rel of tracked) {
        if (existsSync(join(root, rel)) && !isTracked(root, rel)) {
          problems.push(`${rel} is not tracked by git`);
        }
      }
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true });
  }
  return problems;
}

/** CLI entry. Returns the exit code. */
export async function main(
  argv: readonly string[],
  root: string,
  options: LockOptions = {},
): Promise<number> {
  try {
    if (argv.includes('--check')) {
      const problems = await check(root, options);
      for (const p of problems) console.error(`routes:check: ${p}`);
      if (problems.length > 0) {
        console.error('Run `pnpm --filter web routes:gen` and commit the result.');
        return 1;
      }
      console.log('routes:check: generated files are up to date');
      return 0;
    }
    if (argv.includes('--core')) {
      await generateCore(root, options);
      console.log(`routes:gen:core: wrote ${CORE_DIR}/`);
      return 0;
    }
    await generate(root, options);
    console.log(`routes:gen: wrote ${MOUNTS_REL} and ${TREE_REL}`);
    return 0;
  } catch (error) {
    console.error(`routes: ${error instanceof Error ? error.message : String(error)}`);
    return 1;
  }
}

if (import.meta.main) {
  process.exitCode = await main(process.argv.slice(2), resolve(import.meta.dirname, '..'));
}
