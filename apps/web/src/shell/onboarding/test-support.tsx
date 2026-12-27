/**
 * Test helpers of the first-run checklist: the real MSW handlers behind the app's own API, the
 * test route tree and fixture services whose onboarding gate is pending. Not part of the app.
 */
import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { render, waitFor } from '@testing-library/react';
import type { PlatformApi } from '@/data/api';
import { MOCK_PENDING_USER_ID, MOCK_USERS } from '@/mocks/fixtures';
import { createAppRouter } from '@/router';
import type { OnboardingState } from '@/shell/onboarding/types';
import type { ShellServices } from '@/shell/services';
import { makeLayer } from '@/test/data-layer';
import { createFixtureServices } from '@/test/fixtures/services';
import { createTestRouteTree } from '@/test/route-tree';
import { createOnboardingGate } from './state';

/** The index of the pending fictional person (Priya Rao) in the mock users, for `signInMock`. */
export const PENDING_USER_INDEX = MOCK_USERS.findIndex((u) => u.user.id === MOCK_PENDING_USER_ID);

export interface RenderedWelcome {
  router: ReturnType<typeof createAppRouter>;
  queryClient: QueryClient;
  services: ShellServices;
}

/** Renders the test route tree at `url` as a member whose onboarding is `state` (default pending). */
export async function renderOnboarding(
  url: string,
  { api, userId, state = 'pending' }: { api: PlatformApi; userId: string; state?: OnboardingState },
): Promise<RenderedWelcome> {
  const { queryClient } = makeLayer();
  const services: ShellServices = {
    ...createFixtureServices({ role: 'member', api, userId }),
    onboarding: createOnboardingGate(state),
  };
  const router = createAppRouter({
    queryClient,
    shell: services,
    history: createMemoryHistory({ initialEntries: [url] }),
    routeTree: createTestRouteTree(services.registry.modules),
  });
  await router.load();
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await waitFor(() => {
    if (router.state.status !== 'idle' || router.state.isLoading) throw new Error('router busy');
  });
  return { router, queryClient, services };
}
