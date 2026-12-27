import { QueryClientProvider } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRouteWithContext,
  createRoute,
  RouterProvider,
  type AnyRoute,
} from '@tanstack/react-router';
import { render, waitFor, type RenderResult } from '@testing-library/react';
import type { ComponentType } from 'react';
import { createQueryClient } from '@/query-client';
import { createAppRouter } from '@/router';
import type { routeTree } from '@/routeTree.gen';
import { refRouteOptions } from '@/shell/routes/r';
import { rootRouteOptions, type RouterContext } from '@/shell/routes/root';
import type { ShellServices } from '@/shell/services';
import { FixtureDestination } from './route-tree';

/**
 * Renders `Page` as the content of `/` inside the real app frame (module rail, view bar, peek host),
 * with `/r/$` and the fixture task routes beside it. For tests of components that link to refs
 * (`EntityLink`, `EntityChip`) outside any module's own routes.
 */
export async function renderLinks(
  Page: ComponentType,
  { services, url = '/', entries }: { services: ShellServices; url?: string; entries?: string[] },
): Promise<RenderResult & { router: ReturnType<typeof createAppRouter> }> {
  const root = createRootRouteWithContext<RouterContext>()({ ...rootRouteOptions });
  const child = (path: string, options: object): AnyRoute =>
    createRoute({ getParentRoute: () => root, path, ...options } as never) as AnyRoute;
  const tree = root.addChildren([
    child('/', { component: Page, staticData: { title: 'Home', icon: 'home' } }),
    child('/r/$', refRouteOptions),
    child('/tasks/$ref', { component: FixtureDestination }),
    child('/inbox', { component: FixtureDestination, staticData: { title: 'Inbox' } }),
  ]) as unknown as typeof routeTree;
  const queryClient = createQueryClient();
  const router = createAppRouter({
    queryClient,
    shell: services,
    history: createMemoryHistory({ initialEntries: entries ?? [url] }),
    routeTree: tree,
  });
  await router.load();
  const result = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await waitFor(() => {
    if (router.state.status !== 'idle' || router.state.isLoading) throw new Error('router busy');
  });
  return { router, ...result };
}
