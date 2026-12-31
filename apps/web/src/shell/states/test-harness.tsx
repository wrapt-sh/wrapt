/**
 * Shared by the component tests of Settings and Admin: the real MSW handlers behind the app's own
 * API, a data layer over the app's `QueryClient` and the test route tree. Not part of the app.
 */
import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { render, waitFor } from '@testing-library/react';
import { createAppApi, type PlatformApi } from '@/data/api';
import { createSessionStore, type SessionStore } from '@/data/session';
import { findMockUser, MOCK_USERS } from '@/mocks/fixtures';
import { mockState, startMockSession } from '@/mocks/state';
import { createAppRouter } from '@/router';
import type { ModuleManifest, Role } from '@/shell/sdk';
import type { ShellServices } from '@/shell/services';
import { createTestRouteTree } from '@/test/route-tree';
import { makeLayer } from '@/test/data-layer';
import { createFixtureServices } from '@/test/fixtures/services';

export const BASE = 'http://localhost:3000';

export interface MockSignedIn {
  api: PlatformApi;
  store: SessionStore;
  csrf: string;
  /** The mock server's id of the signed-in user. */
  userId: string;
}

/** Signs the mock server in as a fixture user and returns the app's API with that session's CSRF token. */
export function signInMock(index = 0): MockSignedIn {
  const found = MOCK_USERS[index];
  if (!found || !findMockUser(found.user.id)) throw new Error('no such fixture user');
  const session = startMockSession(found.user.id);
  const store = createSessionStore();
  store.getState().setSession({
    csrfToken: session.csrfToken,
    userId: found.user.id,
    role: found.role,
  });
  mockState.sessions = [];
  return {
    api: createAppApi({ baseUrl: BASE, release: 'dev', session: store }),
    store,
    csrf: session.csrfToken,
    userId: found.user.id,
  };
}

export interface RenderShellOptions {
  /** The viewer's role in the shell (not the mock server's user). */
  role?: Role;
  /** The viewer's id as the mock server knows it (default: the fixture id). */
  userId?: string;
  api: PlatformApi;
  modules?: readonly ModuleManifest[];
  pluginRefusals?: ShellServices['pluginRefusals'];
}

export interface RenderShellResult {
  container: HTMLElement;
  unmount: () => void;
  router: ReturnType<typeof createAppRouter>;
  queryClient: QueryClient;
  services: ShellServices;
}

/** Renders the app's routes (the test tree) at `url` with a real data layer. */
export async function renderShell(
  url: string,
  { role = 'admin', userId, api, modules, pluginRefusals }: RenderShellOptions,
) {
  const { queryClient } = makeLayer();
  const services = createFixtureServices({
    role,
    api,
    ...(userId ? { userId } : {}),
    ...(modules ? { modules } : {}),
    ...(pluginRefusals ? { pluginRefusals } : {}),
  });
  const router = createAppRouter({
    queryClient,
    shell: services,
    history: createMemoryHistory({ initialEntries: [url] }),
    routeTree: createTestRouteTree(services.registry.modules),
  });
  await router.load();
  const view = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await waitFor(() => {
    if (router.state.status !== 'idle' || router.state.isLoading) throw new Error('router busy');
  });
  return { container: view.container, unmount: view.unmount, router, queryClient, services };
}
