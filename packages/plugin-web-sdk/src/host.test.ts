import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { SDK_VERSION, sdkFit } from './host.ts';
import { SHARED_LIBRARIES } from './shared.ts';

const json = (path: string) =>
  JSON.parse(readFileSync(resolve(import.meta.dirname, path), 'utf8')) as {
    version: string;
    dependencies: Record<string, string>;
  };

describe('the version of the SDK', () => {
  it('is the one in package.json', () => {
    expect(SDK_VERSION).toBe(json('../package.json').version);
  });

  it.each([
    ['1.4.2', '1.4.2', 'fits'],
    ['1.4.2', '1.0.0', 'fits'],
    ['1.4.2', '1.4.3', 'plugin_newer'],
    ['1.4.2', '1.5.0', 'plugin_newer'],
    ['1.4.2', '2.0.0', 'plugin_newer'],
    ['2.0.0', '1.9.9', 'plugin_older'],
    ['1.0.0', '0.9.0', 'plugin_older'],
    // Before 1.0 a minor version may break what was there.
    ['0.3.1', '0.3.0', 'fits'],
    ['0.3.1', '0.2.9', 'plugin_older'],
    ['0.3.1', '0.4.0', 'plugin_newer'],
    ['0.3.1', '0.3.2', 'plugin_newer'],
    ['1.4.2', 'latest', 'plugin_older'],
  ] as const)('app %s, plugin %s: %s', (app, plugin, fit) => {
    expect(sdkFit(app, plugin)).toBe(fit);
  });
});

describe('the shared libraries', () => {
  it('have the versions that the app has', () => {
    const { dependencies } = json('../../../apps/web/package.json');
    for (const { package: name, version } of Object.values(SHARED_LIBRARIES)) {
      if (name !== null) expect(dependencies[name]).toBe(version);
    }
  });
});
