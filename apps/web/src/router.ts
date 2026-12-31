import type { QueryClient } from '@tanstack/react-query';
import { createRouter, type RouterHistory } from '@tanstack/react-router';
import type { ShellServices } from './shell/services';
import { NotFound } from './shell/frame/NotFound';
import { RouteError } from './shell/frame/RouteError';
import { commitResolvedLocation } from './shell/projects/guard';
import { createProjectsRewrite, moduleSegmentsOf } from './shell/projects/rewrite';
import { withPluginRoutes, type ModuleRoute } from './shell/plugin-host/routes';
import { routeTree } from '@/routeTree.gen';

export interface AppRouterOptions {
  queryClient: QueryClient;
  shell: ShellServices;
  history?: RouterHistory;
  /** The pages of the plugins that this page loaded. */
  pluginRoutes?: readonly ModuleRoute[] | undefined;
  /**
   * Tests only: a code-based tree with the same root and shell route options plus fixture module
   * routes (src/test/route-tree.tsx). The app always uses the generated tree.
   */
  routeTree?: typeof routeTree;
}

export function createAppRouter({
  queryClient,
  shell,
  history,
  pluginRoutes = [],
  routeTree: tree = routeTree,
}: AppRouterOptions) {
  const moduleBasePaths = shell.registry.modules.map((m) => m.basePath);
  const router = createRouter({
    routeTree: withPluginRoutes(tree, pluginRoutes),
    context: { queryClient, shell },
    defaultPreload: 'intent',
    defaultPreloadStaleTime: 0,
    defaultErrorComponent: RouteError,
    defaultNotFoundComponent: NotFound,
    scrollRestoration: true,
    // Project URLs (ADR-0112, plan D1): `/halcyon/tasks` is `/tasks` inside the route tree. Pure,
    // and the identity unless the bootstrap turned isolation on.
    rewrite: createProjectsRewrite({ moduleBasePaths }),
    ...(history ? { history } : {}),
  });
  // The current project is the one of the committed public URL, never of a preload or a
  // cancelled navigation: only the router's `onResolved` (and the location it started on) set it.
  const moduleSegments = moduleSegmentsOf(moduleBasePaths);
  commitResolvedLocation(router.state.location.publicHref, moduleSegments);
  router.subscribe('onResolved', ({ toLocation }) => {
    commitResolvedLocation(toLocation.publicHref, moduleSegments);
  });
  return router;
}

declare module '@tanstack/react-router' {
  interface Register {
    router: ReturnType<typeof createAppRouter>;
  }
}
