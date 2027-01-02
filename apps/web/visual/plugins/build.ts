/**
 * Builds what `run-time.visual.ts` compares, into `dist-visual-plugins/`: a Wrapt without plugins
 * into which the page loads Tasks, Boards and Counters (`run-time`), and the same Wrapt with Tasks
 * and Boards in its build (`built-in`). `installed.json` is what the start data says about the plugins.
 *
 * `--release` leaves the mock server out, for `measure.ts`.
 */
import { execFileSync } from 'node:child_process';
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { build } from 'vite';
import { buildPluginWeb, servedAs } from '@wrapt/plugin-web-sdk/build';
import { buildAppPlugin } from '../../scripts/build-plugin-web.ts';
import { generateCore } from '../../scripts/route-gen.ts';
import { defaultLockFile } from '../../scripts/web-paths.ts';

const root = resolve(import.meta.dirname, '../..');
const repository = resolve(root, '../..');

/** The app of the core, with the modules in `.core/`. */
async function buildApp(outDir: string, mode: string, withoutPlugins: boolean): Promise<void> {
  process.env.WRAPT_WEB_CORE = '1';
  const { default: config } = await import('../../vite.config.ts');
  const own = config({ mode, command: 'build' });
  const plugins = (own.plugins ?? []).filter(
    (plugin) =>
      withoutPlugins ||
      !(plugin && typeof plugin === 'object' && 'name' in plugin) ||
      !plugin.name.startsWith('wrapt:core-'),
  );
  await build({
    ...own,
    plugins,
    root,
    mode,
    configFile: false,
    logLevel: 'warn',
    build: { ...own.build, outDir, emptyOutDir: true },
  });
}

/** Our plugins whose screens are compared. */
const OURS = ['tasks', 'boards'];

/** A lock file that calls them a part of the core, for the build that has them inside. */
function lockWithOurs(folder: string): string {
  const lock = JSON.parse(readFileSync(defaultLockFile(root), 'utf8')) as {
    plugins: { id: string; path: string }[];
  };
  for (const { id, path } of lock.plugins) {
    const manifest = JSON.parse(
      readFileSync(join(repository, path, 'wrapt-plugin.json'), 'utf8'),
    ) as { plugin: object };
    if (OURS.includes(id)) manifest.plugin = { ...manifest.plugin, core: true };
    mkdirSync(join(folder, path), { recursive: true });
    writeFileSync(join(folder, path, 'wrapt-plugin.json'), JSON.stringify(manifest));
  }
  const file = join(folder, 'plugins.lock');
  writeFileSync(file, JSON.stringify(lock));
  return file;
}

type World = 'built-in' | 'run-time';

async function buildWorld(world: World, outDir: string, mode: string): Promise<void> {
  if (world === 'built-in') {
    const temporary = mkdtempSync(join(tmpdir(), 'wrapt-plugins-'));
    try {
      await generateCore(root, { lockFile: lockWithOurs(temporary) });
    } finally {
      rmSync(temporary, { recursive: true, force: true });
    }
    await buildApp(join(outDir, world), mode, false);
    return;
  }
  await generateCore(root);
  await buildApp(join(outDir, world), mode, true);
  const at = (id: string, version: string) => join(outDir, world, 'plugins', id, version);
  const tasks = await buildAppPlugin('tasks', at('tasks', '1.0.0'));
  const boards = await buildAppPlugin('boards', at('boards', '1.0.0'));
  const counters = await buildPluginWeb({
    root: join(repository, 'packages/plugin-web-sdk/examples/counters/web'),
    outDir: at('counters', '1.0.0'),
  });
  writeFileSync(
    join(outDir, 'installed.json'),
    JSON.stringify([
      servedAs({ id: 'tasks', name: 'Tasks', version: '1.0.0' }, tasks),
      servedAs({ id: 'boards', name: 'Boards', version: '1.0.0' }, boards),
      servedAs({ id: 'counters', name: 'Counters', version: '1.0.0' }, counters),
    ]),
  );
}

if (import.meta.main) {
  const [world] = process.argv.slice(2).filter((arg) => !arg.startsWith('--'));
  const release = process.argv.includes('--release');
  const outDir = resolve(root, release ? 'dist-plugins' : 'dist-visual-plugins');
  if (world === undefined) {
    // One process each: the route generator reads the list of modules once. The core comes last, so
    // that `.core/` is that of the core again.
    for (const next of ['built-in', 'run-time'] satisfies World[]) {
      const args = [import.meta.filename, next, ...(release ? ['--release'] : [])];
      execFileSync(process.execPath, args, { stdio: 'inherit' });
    }
    console.log(`Built ${outDir}`);
  } else {
    await buildWorld(world as World, outDir, release ? 'production' : 'mock');
  }
}
