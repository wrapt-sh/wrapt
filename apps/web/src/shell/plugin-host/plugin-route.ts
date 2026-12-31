import {
  createRoute,
  type AnyRoute,
  type Register,
  type ResolveParams,
  type RootRoute,
  type RouteOptions,
} from '@tanstack/react-router';
import type { QueryClient } from '@tanstack/react-query';
import type { CurrentUser } from '../user';

/** What `Route.useRouteContext()` gives in a plugin's screen. */
export interface PluginRouteContext {
  queryClient: QueryClient;
  shell: { user: CurrentUser; prefs: { singleKeyShortcuts: boolean } };
}

type PluginRoot = RootRoute<Register, undefined, PluginRouteContext>;

let appRoot: AnyRoute | undefined;

/** The host names the root of its tree before the router starts. */
export function setPluginRoot(root: AnyRoute): void {
  appRoot = root;
}

/**
 * A page of a plugin, at a full path under the `basePath` of its module:
 *
 * ```tsx
 * export const Route = pluginRoute('/counters/$key')({ component: CounterPage });
 * ```
 *
 * The options are those of TanStack Router's `createRoute`. The app is the parent, so its frame,
 * its guards and its search parameters (`peek`) are around the page.
 */
export function pluginRoute<const TPath extends `/${string}`>(path: TPath) {
  return <TSearchValidator = undefined>(
    options: Omit<
      RouteOptions<
        Register,
        PluginRoot,
        TPath,
        TPath,
        TPath,
        TPath,
        TSearchValidator,
        ResolveParams<TPath>
      >,
      'getParentRoute' | 'path' | 'id'
    >,
  ) =>
    createRoute<Register, PluginRoot, TPath, TPath, TPath, TPath, TSearchValidator>({
      ...options,
      path,
      getParentRoute: () => {
        if (!appRoot) throw new Error('The route of a plugin was used outside Wrapt.');
        return appRoot;
      },
    } as never);
}
