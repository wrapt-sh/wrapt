/**
 * Adds the routes of plugins to the generated route tree, with public parts of the router only:
 * `createRoute` with a full path and the app's root as its parent (`plugin-route.ts`), the `children`
 * of a route, and `addChildren`. `addChildren` replaces the children, so the generated ones are kept
 * and passed again. It must happen before `createRouter` reads the tree. `routes.test.ts` fails when
 * an update of the library changes any of it.
 */
import type { AnyRoute } from '@tanstack/react-router';
import { setPluginRoot } from './plugin-route';

/** A route as a plugin exports it (`pluginRoute`). */
export type ModuleRoute = AnyRoute;

/** The children that the app itself gave a tree, before any plugin's. */
const generated = new WeakMap<object, readonly AnyRoute[]>();

export function childrenOf(tree: AnyRoute): readonly AnyRoute[] {
  const children: unknown = tree.children;
  if (typeof children !== 'object' || children === null) {
    throw new Error('The route tree has no children: the router library may have changed.');
  }
  return Object.values(children) as AnyRoute[];
}

/** The path a plugin's route was made with. */
export const pathOf = (route: ModuleRoute): string => {
  const { path } = route.options as { path?: string };
  return path ?? '';
};

/** `tree` with the plugins' routes as further children of its root. */
export function withPluginRoutes<T extends AnyRoute>(tree: T, routes: readonly ModuleRoute[]): T {
  const own = generated.get(tree) ?? childrenOf(tree);
  if (routes.length === 0 && !generated.has(tree)) return tree;
  generated.set(tree, own);
  setPluginRoot(tree);
  return tree.addChildren([...own, ...routes] as never) as unknown as T;
}
