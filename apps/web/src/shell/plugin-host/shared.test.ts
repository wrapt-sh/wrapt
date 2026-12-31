import { readFileSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { SDK_VERSION, SHARED_KEY } from '@wrapt/plugin-web-sdk/host';
import { shimText } from '@wrapt/plugin-web-sdk/shared';
import { describe, expect, it } from 'vitest';
import { provideShared, SHARED } from './shared';

const web = resolve(import.meta.dirname, '../../..');
const sdk = resolve(web, '../../packages/plugin-web-sdk');
const readJson = (file: string) => JSON.parse(readFileSync(file, 'utf8')) as unknown;
const { dependencies } = readJson(resolve(web, 'package.json')) as {
  dependencies: Record<string, string>;
};

const packageOf = (specifier: string): string | null =>
  specifier.startsWith('@wrapt/') ? null : specifier.replace(/\/jsx-runtime$/, '');

/** What the app shares now, in the form of `shared.json`. */
const present = Object.fromEntries(
  Object.entries(SHARED).map(([specifier, namespace]) => {
    const name = packageOf(specifier);
    return [
      specifier,
      {
        package: name,
        version: name === null ? null : (dependencies[name] ?? 'missing'),
        // Node adds `module.exports` to the namespace of a CommonJS package.
        names: Object.keys(namespace)
          .filter((key) => /^[\w$]+$/.test(key))
          .sort(),
      },
    ];
  }),
);

describe('the shared libraries', () => {
  // `pnpm --filter web plugin-sdk:names` writes the list. A name or a version that changes there is a
  // change of the SDK: see "Versions" in packages/plugin-web-sdk/README.md.
  const file = resolve(sdk, 'shared.json');
  const writes = process.env.WRAPT_UPDATE_SHARED === '1';
  if (writes) writeFileSync(file, `${JSON.stringify(present, null, 2)}\n`);

  it('are the ones that the SDK lists, with the same versions and names', () => {
    expect(present).toEqual(readJson(file));
  });

  it('belong to the version of the SDK that its package has', () => {
    expect(readJson(resolve(sdk, 'package.json'))).toMatchObject({ version: SDK_VERSION });
  });

  // The list was read before it was written.
  it.skipIf(writes)(
    'reach a plugin as the same objects through the file of the import map',
    async () => {
      provideShared();
      for (const [specifier, namespace] of Object.entries(SHARED)) {
        const url = `data:text/javascript,${encodeURIComponent(shimText(specifier))}`;
        const shim = (await import(/* @vite-ignore */ url)) as Record<string, unknown>;
        const names = Object.keys(shim);
        expect(names.length).toBeGreaterThan(0);
        for (const name of names) {
          expect(shim[name]).toBe((namespace as Record<string, unknown>)[name]);
        }
      }
      expect((globalThis as Record<symbol, unknown>)[Symbol.for(SHARED_KEY)]).toBe(SHARED);
    },
  );
});
