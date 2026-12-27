import { readFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const root = join(dirname(fileURLToPath(import.meta.url)), '..');
const require = createRequire(import.meta.url);

describe('apps/web/msw/mockServiceWorker.js (plan D16)', () => {
  it('is the file `msw init` writes for the installed msw version', () => {
    const installed = readFileSync(
      join(dirname(require.resolve('msw/package.json')), 'lib', 'mockServiceWorker.js'),
      'utf8',
    );
    const committed = readFileSync(join(root, 'msw', 'mockServiceWorker.js'), 'utf8');
    // Failing here means msw was upgraded: run `pnpm --filter web exec msw init msw --no-save` and commit it.
    expect(committed).toBe(installed);
  });
});
