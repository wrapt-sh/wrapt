import { QueryClient } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from '@tanstack/react-router';
import { describe, expect, it } from 'vitest';
import { routeTree } from '@/routeTree.gen';
import { pluginRoute } from './plugin-route';
import { checkPluginRoutes, childrenOf, withPluginRoutes } from './routes';

/**
 * What `routes.ts` relies on. When an update of the router library breaks one of these, plugins would
 * have no pages: change `routes.ts` and `plugin-route.ts`, nothing else knows about it.
 */
describe('the routes of plugins', () => {
  const tree = () => {
    const root = createRootRoute();
    const home = createRoute({ getParentRoute: () => root, path: '/' });
    return root.addChildren({ home });
  };
  const routerOf = (routes: ReturnType<typeof withPluginRoutes>, url = '/') =>
    createRouter({
      routeTree: routes,
      history: createMemoryHistory({ initialEntries: [url] }),
      context: { queryClient: new QueryClient() },
    });
  const list = pluginRoute('/counters/')({
    validateSearch: (s) => ({ q: typeof s.q === 'string' ? s.q : '' }),
  });
  const item = pluginRoute('/counters/$key')({});

  it('are added with public parts of the router only', () => {
    const root = tree();
    expect(typeof root.addChildren).toBe('function');
    expect(childrenOf(root)).toHaveLength(1);
    expect(() => childrenOf({ children: undefined } as never)).toThrow(/router library/);
  });

  it('get the ids and paths that file routes get, next to the routes of the app', () => {
    const router = routerOf(withPluginRoutes(tree(), [list, item]));
    expect(Object.keys(router.routesById).sort()).toEqual([
      '/',
      '/counters/',
      '/counters/$key',
      '__root__',
    ]);
    expect(list.fullPath).toBe('/counters/');
    expect(list.to).toBe('/counters');
  });

  it('match with parameters and their own search rules', async () => {
    const router = routerOf(withPluginRoutes(tree(), [list, item]), '/counters/CT-4');
    await router.load();
    expect(router.state.matches.at(-1)).toMatchObject({
      routeId: '/counters/$key',
      params: { key: 'CT-4' },
    });
    await router.navigate({ to: '/counters', search: { q: 'open' } } as never);
    expect(router.state.matches.at(-1)).toMatchObject({
      routeId: '/counters/',
      search: { q: 'open' },
    });
  });

  it('are replaced, and not added up, when the tree is used again', () => {
    const root = tree();
    routerOf(withPluginRoutes(root, [list, item]));
    expect(Object.keys(routerOf(withPluginRoutes(root, [])).routesById).sort()).toEqual([
      '/',
      '__root__',
    ]);
  });

  it('are tried with the real router first, and leave nothing behind', () => {
    const before = childrenOf(routeTree);
    const address = window.location.href;
    checkPluginRoutes(routeTree, [list, item]);
    expect(childrenOf(routeTree)).toEqual(before);
    const twice = () => {
      checkPluginRoutes(routeTree, [list, pluginRoute('/counters/')({})]);
    };
    expect(twice).toThrow('The router refuses its pages "/counters/", "/counters/": ');
    // An address of the app itself.
    expect(() => {
      checkPluginRoutes(routeTree, [pluginRoute('/inbox')({})]);
    }).toThrow(/refuses/);
    expect(childrenOf(routeTree)).toEqual(before);
    expect(window.location.href).toBe(address);
  });

  it('fit into the generated tree of the app and leave its routes alone', () => {
    const before = childrenOf(routeTree);
    const router = routerOf(withPluginRoutes(routeTree, [list, item]));
    expect(router.routesById).toHaveProperty(['/counters/$key']);
    expect(router.routesById).toHaveProperty(['/inbox']);
    withPluginRoutes(routeTree, []);
    expect(childrenOf(routeTree)).toEqual(before);
  });
});
