import { execFileSync } from 'node:child_process';
import { mkdtempSync, readFileSync, rmSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, relative, resolve } from 'node:path';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import { filesInBundle, pluginPaths } from '../vite-core-only.ts';

const root = resolve(import.meta.dirname, '..');

describe('the code of the plugins', () => {
  it('is found from the manifests, not from a list', async () => {
    const paths = (await pluginPaths(root)).map((path) => relative(root, path));
    expect(paths).toEqual(expect.arrayContaining(['src/modules/crm', 'src/modules/tasks']));
    expect(paths).toContain('src/shell/mail');
    expect(paths).not.toContain('src/modules/threads');
    expect(paths).not.toContain('src/modules/loops');
  });

  it('is reported when a chunk has some of it', () => {
    const file = (path: string, renderedLength: number) => [join(root, path), { renderedLength }];
    const bundle = {
      'assets/a.js': {
        type: 'chunk',
        modules: Object.fromEntries([
          file('src/modules/crm/manifest.ts', 12),
          file('src/modules/crm/routes/index.tsx?tsr-split=component', 40),
          file('src/modules/crm/unused.ts', 0),
          file('src/modules/crm-like/manifest.ts', 9),
          file('src/shell/review/OutreachCard.tsx', 7),
          file('src/shell/review/ReviewRow.tsx', 7),
        ]) as Record<string, { renderedLength: number }>,
      },
      'assets/a.css': { type: 'asset' },
    };
    const found = filesInBundle(bundle, [
      join(root, 'src/modules/crm/'),
      join(root, 'src/shell/review/Outreach'),
    ]);
    expect(found.map((path) => relative(root, path))).toEqual([
      'src/modules/crm/manifest.ts',
      'src/modules/crm/routes/index.tsx',
      'src/shell/review/OutreachCard.tsx',
    ]);
  });
});

// The build of `pnpm build:core`; it fails by itself when code of a plugin is in the bundle.
describe('the core build', () => {
  const out = mkdtempSync(join(tmpdir(), 'core-build-'));
  let entries: string[] = [];

  beforeAll(() => {
    const env: NodeJS.ProcessEnv = { ...process.env, WRAPT_WEB_CORE: '1', NODE_ENV: 'production' };
    delete env.VITEST; // vite.config.ts leaves the router plugin out for Vitest
    const run = (...args: string[]) =>
      execFileSync(process.execPath, args, { cwd: root, env, stdio: 'pipe', encoding: 'utf8' });
    run('scripts/route-gen.ts', '--core');
    run('node_modules/vite/bin/vite.js', 'build', '--outDir', out, '--emptyOutDir');
    const manifest = readFileSync(join(out, '.vite/manifest.json'), 'utf8');
    entries = Object.keys(JSON.parse(manifest) as object);
  }, 120_000);

  afterAll(() => {
    rmSync(out, { recursive: true, force: true });
  });

  it('has the pages of Threads and Loops', () => {
    const modules = entries.flatMap((file) => /^src\/modules\/([^/]+)\//.exec(file)?.[1] ?? []);
    expect([...new Set(modules)].sort()).toEqual(['loops', 'threads']);
  });

  it('has no chunk that starts from the code of a plugin', async () => {
    const paths = await pluginPaths(root);
    const own = entries.filter((file) => paths.some((path) => join(root, file).startsWith(path)));
    expect(own).toEqual([]);
  });
});
