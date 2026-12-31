import { index, rootRoute, route, type VirtualRouteNode } from '@tanstack/virtual-file-routes';
import { moduleMounts } from './module-mounts.gen';

/**
 * Shell-owned virtual route config: the root route, Home, the shell routes and the generated
 * module mounts. Each shell route's options live in src/shell/routes/<name>.tsx; the files here
 * are thin wrappers, so the test route tree (src/test/route-tree.tsx) mounts the same options.
 * Wrappers pass a copy (`{ ...options }`): the router writes `id` into the options object it is given,
 * and a second tree built from the same object would throw "cannot have both an id and a path".
 * Loaded by TanStack's generator (through jiti), so it uses only plain imports. The core build
 * calls it with the mounts of its own modules (scripts/route-gen.ts --core).
 */
export const routeConfig = (mounts: VirtualRouteNode[]) =>
  rootRoute('__root.tsx', [
    index('index.tsx'),
    route('/inbox', 'inbox.tsx'),
    route('/inbox/$tab', 'inbox.$tab.tsx'),
    route('/search', 'search.tsx'),
    route('/setup', 'setup.tsx'),
    route('/welcome', 'welcome.tsx'),
    route('/r/$', 'r.$.tsx'),
    route('/plugins/$id/panels/$panel', 'plugins.$id.panels.$panel.tsx'),
    route('/settings', 'settings.tsx', [
      index('settings.index.tsx'),
      route('/$section', 'settings.$section.tsx'),
    ]),
    route('/admin', 'admin.tsx', [
      index('admin.index.tsx'),
      route('/$section', 'admin.$section.tsx'),
    ]),
    ...mounts,
  ]);

export default routeConfig(moduleMounts);
