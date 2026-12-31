/**
 * Packs the SDK for plugins outside this repository:
 *
 *   pnpm --filter @wrapt/plugin-web-sdk pack:sdk [folder]
 *
 * In the repository the build takes the theme, the classes of the UI kit and the types from their
 * sources; the packed file brings them along, and holds JavaScript, because Node runs TypeScript
 * only outside `node_modules`.
 */
import { execFileSync } from 'node:child_process';
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { dirname, join, relative, resolve, sep } from 'node:path';
import ts from 'typescript';
import { kitClasses } from '../src/build/styles.ts';
import { SHARED_LIBRARIES } from '../src/shared.ts';

const own = resolve(import.meta.dirname, '..');
const repository = resolve(own, '../..');
const app = join(repository, 'apps/web');
const declared = {
  app: join(app, 'node_modules/.tmp/app-out/apps/web/src'),
  package: (name: string) => join(repository, 'packages', name, 'node_modules/.tmp/lib-out/src'),
};

/** The parts of the SDK that are only types: their code is in the running app. */
const PARTS = {
  '.': join(declared.app, 'shell/plugin-host/sdk.d.ts'),
  './api': join(declared.app, 'shell/plugin-host/api.d.ts'),
  './editor': join(declared.package('editor'), 'index.d.ts'),
  './ui': join(declared.app, 'shell/plugin-host/ui.d.ts'),
};
/** What the command needs. In the repository these are tools for development, not parts of Wrapt. */
const TOOLS = [
  '@tailwindcss/node',
  '@tailwindcss/oxide',
  'postcss',
  'tailwindcss',
  'typescript',
  'vite',
];
/** The title, icon and tabs in the \`staticData\` of a route. */
const ROUTE_DATA = join(declared.app, 'shell/routes/static-data.d.ts');

interface PackageJson {
  name: string;
  version: string;
  exports: Record<string, string>;
  dependencies?: Record<string, string>;
  devDependencies: Record<string, string>;
  [field: string]: unknown;
}
const readPackage = (folder: string) =>
  JSON.parse(readFileSync(join(folder, 'package.json'), 'utf8')) as PackageJson;

/** Where the source of a declaration file is, so that its imports can be found from there. */
const sourceOf = (file: string): string =>
  file.startsWith(declared.app)
    ? join(app, 'src', relative(declared.app, file))
    : file.replace('/node_modules/.tmp/lib-out/', '/');

/** The declaration file that \`specifier\` means in \`file\`; undefined for a library from outside. */
function declarationFor(specifier: string, file: string): string | undefined {
  let base: string;
  if (specifier.startsWith('.')) base = join(dirname(file), specifier);
  else if (specifier.startsWith('@/')) base = join(declared.app, specifier.slice(2));
  else if (specifier.startsWith('@wrapt/')) {
    const [, name = '', ...rest] = specifier.split('/');
    const target = readPackage(join(repository, 'packages', name)).exports[
      rest.length === 0 ? '.' : `./${rest.join('/')}`
    ];
    if (target === undefined) throw new Error(`${file}: no "${specifier}"`);
    base = join(declared.package(name), relative('src', target));
  } else return undefined;
  const found = [`${base}.d.ts`, `${base}/index.d.ts`, base.replace(/\.[jt]sx?$/, '.d.ts')].find(
    (candidate) => candidate.endsWith('.d.ts') && existsSync(candidate),
  );
  if (!found) throw new Error(`${file}: no declaration of "${specifier}"`);
  return found;
}

/** The version of a library as a file of this repository gets it. */
function installedVersion(library: string, file: string): string {
  const paths = createRequire(sourceOf(file)).resolve.paths(library) ?? [];
  // What a library of ours takes from another library is next to that one.
  const beside = ['@tanstack/react-router', '@tanstack/react-query'].map((name) =>
    dirname(ts.sys.realpath?.(join(app, 'node_modules', name)) ?? '').replace(/\/@tanstack$/, ''),
  );
  const folder = [...paths, ...beside]
    .map((path) => join(path, library))
    .find((path) => existsSync(join(path, 'package.json')));
  if (folder === undefined) throw new Error(`${file} uses ${library}, which is not installed`);
  return readPackage(folder).version;
}

/** Copies the types with all they need, and returns the libraries whose types they use. */
function copyTypes(to: string): Map<string, string> {
  const libraries = new Map<string, string>();
  const place = (file: string) => join(to, relative(repository, sourceOf(file)));
  const queue = [...Object.values(PARTS), ROUTE_DATA];
  const seen = new Set<string>();
  for (let file = queue.pop(); file !== undefined; file = queue.pop()) {
    if (seen.has(file)) continue;
    seen.add(file);
    let text = readFileSync(file, 'utf8');
    const { importedFiles } = ts.preProcessFile(text, true, true);
    // From the end, so that the earlier positions stay right.
    for (const { fileName, pos, end } of [...importedFiles].sort((a, b) => b.pos - a.pos)) {
      if (fileName.endsWith('.css')) continue;
      const found = declarationFor(fileName, file);
      if (found === undefined) {
        const library = fileName.split('/', fileName.startsWith('@') ? 2 : 1).join('/');
        if (!libraries.has(library)) libraries.set(library, installedVersion(library, file));
        continue;
      }
      queue.push(found);
      const path = relative(dirname(place(file)), place(found))
        .split(sep)
        .join('/');
      const specifier = (path.startsWith('.') ? path : `./${path}`).replace(/\.d\.ts$/, '.js');
      const quoted = text.slice(pos, end + 2);
      text = text.slice(0, pos) + quoted.replace(fileName, specifier) + text.slice(end + 2);
    }
    mkdirSync(dirname(place(file)), { recursive: true });
    writeFileSync(place(file), text);
  }
  return libraries;
}

export function packSdk(outDir: string): string {
  const work = mkdtempSync(join(tmpdir(), 'wrapt-plugin-web-sdk-'));
  try {
    const node = (script: string, ...args: string[]) =>
      execFileSync(process.execPath, [script, ...args], { cwd: repository, stdio: 'inherit' });
    const tsc = createRequire(import.meta.url).resolve('typescript/bin/tsc');
    node(tsc, '-b', app, ...['ui', 'editor', 'api-client'].map((name) => `packages/${name}`));

    // The code, in the same places as here.
    node(
      tsc,
      ...['-p', join(own, 'tsconfig.lib.json')],
      ...['--composite', 'false', '--incremental', 'false', '--tsBuildInfoFile', 'null'],
      ...['--emitDeclarationOnly', 'false', '--declaration', '--outDir', work],
    );
    writeFileSync(join(work, 'src/kit-classes.json'), JSON.stringify(kitClasses()));
    mkdirSync(join(work, 'src/styles'));
    for (const file of ['theme.gen.css', 'variants.css']) {
      copyFileSync(join(repository, 'packages/ui/src', file), join(work, 'src/styles', file));
    }
    for (const file of ['README.md', 'shared.json', 'tsconfig.plugin.json']) {
      copyFileSync(join(own, file), join(work, file));
    }
    cpSync(join(repository, 'LICENSE'), join(work, 'LICENSE'));

    const types = copyTypes(join(work, 'types'));
    // What the page has: the plugin's own compiler needs their types, and nothing gets a copy.
    const shared = new Map(
      Object.values(SHARED_LIBRARIES).flatMap(({ package: name, version }) =>
        name !== null && version !== null ? [[name, version] as const] : [],
      ),
    );
    for (const name of shared.keys()) types.delete(name);
    for (const name of ['@types/react', '@types/react-dom']) {
      types.set(name, installedVersion(name, PARTS['.']));
    }
    const at = (file: string) => `./${join('types', relative(repository, sourceOf(file)))}`;
    const source = readPackage(own);
    const tools = TOOLS.map((name) => [name, source.devDependencies[name] ?? ''] as const);
    for (const field of ['devDependencies', 'private', 'scripts'])
      Reflect.deleteProperty(source, field);
    const code = (file: string) => file.replace(/\.ts$/, '.js');
    // One file for the plugin's compiler: the parts, and what they add to the router's types.
    writeFileSync(
      join(work, 'index.d.ts'),
      `/// <reference types="vite/client" />\nimport '${at(ROUTE_DATA).replace(/\.d\.ts$/, '.js')}';\nexport * from '${at(PARTS['.']).replace(/\.d\.ts$/, '.js')}';\n`,
    );
    const manifest: PackageJson = {
      ...source,
      files: ['index.d.ts', 'shared.json', 'src', 'tsconfig.plugin.json', 'types', '!**/*.test.*'],
      bin: { 'wrapt-plugin-web': './src/cli.js' },
      exports: {
        '.': { types: './index.d.ts' },
        ...Object.fromEntries(
          Object.entries(PARTS)
            .filter(([part]) => part !== '.')
            .map(([part, file]) => [part, { types: at(file) }]),
        ),
        ...Object.fromEntries(
          Object.entries(source.exports).map(([part, file]) => [part, code(file)]),
        ),
      } as unknown as Record<string, string>,
      dependencies: Object.fromEntries([...tools, ...types].sort(([a], [b]) => (a < b ? -1 : 1))),
      peerDependencies: Object.fromEntries(
        [...shared].map(([name, version]) => [
          name,
          `>=${version.split('.')[0] ?? '0'}.0.0 <=${version}`,
        ]),
      ),
    };
    writeFileSync(join(work, 'package.json'), `${JSON.stringify(manifest, null, 2)}\n`);

    mkdirSync(outDir, { recursive: true });
    execFileSync('npm', ['pack', '--silent', '--pack-destination', work], { cwd: work });
    const [archive] = readdirSync(work).filter((name) => name.endsWith('.tgz'));
    if (archive === undefined) throw new Error('npm made no file');
    const target = join(outDir, archive);
    rmSync(target, { force: true });
    copyFileSync(join(work, archive), target);
    return target;
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  console.log(`Packed ${packSdk(resolve(process.argv[2] ?? join(own, 'dist')))}`);
}
