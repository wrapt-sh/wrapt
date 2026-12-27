import { QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { configure, render, type RenderResult } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer, type DataLayer } from '@/data/layer';
import { sessionStore } from '@/data/session';
import { handlers } from '@/mocks/handlers';
import { MOCK_USERS } from '@/mocks/fixtures';
import { resetMockInbox, mockInbox, raiseMockItem } from '@/mocks/inbox';
import { resetMockViews } from '@/mocks/views';
import { resetMockState, startMockSession } from '@/mocks/state';
import { createAppRouter } from '@/router';
import { createDefaultShellServices } from '@/shell/services';
import { newQueryClient } from './data-layer';
export const inboxServer = setupServer(...handlers);
export const inboxUser = required(MOCK_USERS[0]).user;
let layers: DataLayer[] = [];
export function setupInboxTests() {
  // Cold links can walk five real MSW pages, rendering the initial 200 rows along the way.
  // Never shorter than what the project's setup file asks for (setup.browser.ts).
  configure((current) => ({ asyncUtilTimeout: Math.max(current.asyncUtilTimeout, 5000) }));
  beforeAll(() => {
    inboxServer.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    inboxServer.close();
  });
  beforeEach(() => {
    localStorage.clear();
    resetMockState();
    resetMockInbox();
    resetMockViews();
    const session = startMockSession(inboxUser.id);
    sessionStore
      .getState()
      .setSession({ csrfToken: session.csrfToken, userId: inboxUser.id, role: 'admin' });
  });
  afterEach(() => {
    inboxServer.resetHandlers();
    for (const layer of layers) {
      layer.dispose();
      layer.queryClient.clear();
    }
    layers = [];
    setDataLayer(undefined);
    sessionStore.getState().reset();
  });
}
export function seedInbox(count: number) {
  required(mockInbox.items.get(inboxUser.id)).clear();
  return Array.from({ length: count }, (_, index) =>
    raiseMockItem(inboxUser.id, {
      title: `Notification ${String(index + 1)}`,
      created_at: new Date(Date.UTC(2026, 9, 24, 12) - index * 1000).toISOString(),
    }),
  );
}
export async function openInbox(
  url = '/inbox',
  role: 'admin' | 'member' | 'guest' = 'admin',
): Promise<
  RenderResult & {
    router: ReturnType<typeof createAppRouter>;
    queryClient: ReturnType<typeof newQueryClient>;
    layer: DataLayer;
    services: ReturnType<typeof createDefaultShellServices>;
  }
> {
  const queryClient = newQueryClient();
  const base = createDefaultShellServices();
  const services = {
    ...base,
    user: { ...base.user, ...inboxUser, role },
    api: createAppApi({ release: 'test' }),
  };
  const layer = createDataLayer(queryClient, {
    registry: services.registry,
    viewer: () => ({ role, features: [] }),
  });
  layers.push(layer);
  setDataLayer(layer);
  const router = createAppRouter({
    queryClient,
    shell: services,
    history: createMemoryHistory({ initialEntries: [url] }),
  });
  await router.load();
  const view = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { ...view, router, queryClient, layer, services };
}
export function required<T>(value: T | undefined | null): T {
  if (value == null) throw new Error('Missing test fixture');
  return value;
}
