/**
 * Uses the packed SDK as an author outside this repository does: installs the file in an empty
 * folder, and builds the screens of the example "Counters" there with `wrapt-plugin-web build`.
 *
 *   pnpm --filter @wrapt/plugin-web-sdk pack:try
 */
import { execFileSync, spawnSync } from 'node:child_process';
import { cpSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { tmpdir } from 'node:os';
import { basename, join, resolve } from 'node:path';
import { SHARED_LIBRARIES } from '../src/shared.ts';
import { packSdk } from './pack.ts';

const own = resolve(import.meta.dirname, '..');
const folder = mkdtempSync(join(tmpdir(), 'counters-'));
try {
  const sdk = packSdk(folder);
  const example = join(own, 'examples/counters');
  cpSync(join(example, 'web'), join(folder, 'web'), { recursive: true });
  cpSync(join(example, 'wrapt-plugin.json'), join(folder, 'wrapt-plugin.json'));
  const app = createRequire(resolve(own, '../../apps/web/package.json'));
  const version = (name: string) => (app(`${name}/package.json`) as { version: string }).version;
  const libraries = Object.values(SHARED_LIBRARIES).flatMap(({ package: name }) =>
    name === null ? [] : [name],
  );
  const needs = [...new Set(libraries), '@types/react', '@types/react-dom'];
  writeFileSync(
    join(folder, 'package.json'),
    JSON.stringify({
      name: 'counters',
      private: true,
      type: 'module',
      devDependencies: {
        '@wrapt/plugin-web-sdk': `file:./${basename(sdk)}`,
        ...Object.fromEntries(needs.map((name) => [name, version(name)])),
      },
    }),
  );
  // Every library is in the store already: this repository uses the same versions.
  execFileSync('pnpm', ['install', '--prefer-offline', '--ignore-scripts', '--silent'], {
    cwd: folder,
    stdio: 'inherit',
  });
  const build = () =>
    spawnSync('pnpm', ['exec', 'wrapt-plugin-web', 'build'], { cwd: folder, encoding: 'utf8' });

  const good = build();
  process.stdout.write(good.stdout + good.stderr);
  if (good.status !== 0) throw new Error('The example does not build.');
  console.log(readdirSync(join(folder, 'dist/web')).join('\n'));

  // The types have to be real ones: with a missing library they would allow everything.
  writeFileSync(
    join(folder, 'web/wrong.ts'),
    `import { usePerson } from '@wrapt/plugin-web-sdk';
import { Button } from '@wrapt/plugin-web-sdk/ui';
export const a: number = usePerson('x');
export const b = Button({ variant: 'no such variant' });
`,
  );
  const bad = build();
  const errors = bad.stdout + bad.stderr;
  if (bad.status === 0 || !/wrong\.ts\(3,/.test(errors) || !/wrong\.ts\(4,/.test(errors)) {
    throw new Error(`Wrong types were not found:\n${errors}`);
  }
  console.log('The packed SDK works, and finds wrong types.');
} finally {
  rmSync(folder, { recursive: true, force: true });
}
