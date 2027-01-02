/**
 * Builds the screens of a plugin that is still a part of this app into the `web/` part of a package:
 *
 *   pnpm --filter web build:plugin tasks <folder>
 *
 * Its files import `@/shell/sdk` and the packages of this repository; the plugin gets the same
 * parts from `@wrapt/plugin-web-sdk`, and a copy of its own of a document engine. A plugin with a
 * folder of its own uses `wrapt-plugin-web`.
 */
import { resolve } from 'node:path';
import { buildPluginWeb, PluginBuildError } from '@wrapt/plugin-web-sdk/build';
import type { PluginWebFile } from '@wrapt/plugin-web-sdk/host';
import { moduleWebDir } from './web-paths.ts';

const SDK = '@wrapt/plugin-web-sdk';
const IN_APP = {
  '@/shell/sdk': SDK,
  '@wrapt/ui': `${SDK}/ui`,
  '@wrapt/editor': `${SDK}/editor`,
  '@wrapt/api-client/query': `${SDK}/api`,
  '@wrapt/api-client/files': `${SDK}/api`,
  '@wrapt/api-client/refs': `${SDK}/api`,
};
const TAKES = [
  '@wrapt/board-engine',
  '@wrapt/board-engine/palette',
  '@wrapt/editor/provider',
  '@wrapt/api-client/platform',
];

const appRoot = resolve(import.meta.dirname, '..');

export function buildAppPlugin(id: string, outDir: string): Promise<PluginWebFile> {
  const root = moduleWebDir(appRoot, id);
  if (root === undefined) throw new PluginBuildError(`There is no web code of "${id}".`);
  return buildPluginWeb({ root, outDir, plugin: id, inApp: IN_APP, takes: TAKES });
}

if (import.meta.main) {
  const [id, outDir] = process.argv.slice(2);
  if (id === undefined || outDir === undefined) {
    console.error('Usage: build-plugin-web.ts <module> <output folder>');
    process.exitCode = 2;
  } else {
    try {
      const { sdk } = await buildAppPlugin(id, resolve(outDir));
      console.log(`${id}: built for SDK ${sdk} into ${resolve(outDir)}`);
    } catch (error) {
      console.error(error instanceof PluginBuildError ? error.message : error);
      process.exitCode = 1;
    }
  }
}
