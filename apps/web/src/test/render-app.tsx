import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { render, waitFor } from '@testing-library/react';
import { createQueryClient } from '@/query-client';
import { createAppRouter } from '@/router';
import { createDefaultShellServices, type ShellServices } from '@/shell/services';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';

export interface RenderAppOptions {
  /** Fixture services. Without them the app's own services (its registry and mocks) are used. */
  services?: ShellServices;
  /**
   * Which route tree to mount: `real` is the generated tree (the app as shipped), `test` is the
   * code-based tree of src/test/route-tree.tsx built from `services.registry`. Default: `test`
   * when `services` are given, otherwise `real`. A tree can also be passed directly.
   */
  routeTree?: 'real' | 'test' | NonNullable<Parameters<typeof createAppRouter>[0]['routeTree']>;
}

export interface RenderedApp {
  container: HTMLElement;
  router: ReturnType<typeof createAppRouter>;
  queryClient: QueryClient;
  services: ShellServices;
}

/** Renders an app router at `url` with a memory history and a fresh QueryClient. */
export async function renderApp(url: string, options: RenderAppOptions = {}): Promise<RenderedApp> {
  const services = options.services ?? createDefaultShellServices();
  const choice = options.routeTree ?? (options.services ? 'test' : 'real');
  let tree: NonNullable<Parameters<typeof createAppRouter>[0]['routeTree']> | undefined;
  if (choice === 'test') {
    const { createTestRouteTree } = await import('./route-tree');
    tree = createTestRouteTree(services.registry.modules);
  } else if (choice !== 'real') {
    tree = choice;
  }

  const queryClient = createQueryClient();
  setDataLayer(
    createDataLayer(queryClient, {
      registry: services.registry,
      viewer: () => ({ role: services.user.role, features: services.features }),
    }),
  );
  const router = createAppRouter({
    queryClient,
    shell: services,
    history: createMemoryHistory({ initialEntries: [url] }),
    ...(tree ? { routeTree: tree } : {}),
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
  return { container: result.container, router, queryClient, services };
}
