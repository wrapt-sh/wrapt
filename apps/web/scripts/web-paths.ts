import { existsSync } from 'node:fs';
import { join, resolve } from 'node:path';

/**
 * Where a module's web code lives (ADR-0115 section 3, PL2). A first-party module is
 * `src/modules/<id>`; a plugin's web folder is `<repo>/plugins/<id>/web`. route-gen, module-check
 * and tsconfig.app.json all resolve the same two places.
 */

/** Where `route-gen --core` writes the files of a Wrapt without plugins (git-ignored). */
export const CORE_DIR = '.core';

/** `<repo>/plugins.lock` for the web app at `root` (`<repo>/apps/web`). */
export const defaultLockFile = (root: string): string => resolve(root, '../../plugins.lock');

/** `<repo>/plugins` for the web app at `root`. */
export const defaultPluginsDir = (root: string): string => resolve(root, '../../plugins');

/**
 * The directory holding `manifest.ts` of the module `id`: `src/modules/<id>` first, then
 * `<pluginsDir>/<id>/web`. `undefined` when neither has a manifest.
 */
export function moduleWebDir(
  root: string,
  id: string,
  pluginsDir: string = defaultPluginsDir(root),
): string | undefined {
  const own = join(root, 'src', 'modules', id);
  if (existsSync(join(own, 'manifest.ts'))) return own;
  const plugin = join(pluginsDir, id, 'web');
  if (existsSync(join(plugin, 'manifest.ts'))) return plugin;
  return undefined;
}
