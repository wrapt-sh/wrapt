/**
 * The Revenue screens over the real route tree and MSW's revenue handlers (DT7c-b S1). A module's
 * own tests may not reach the router or the mocks, so the screen tests live here, as Loops' do.
 * Fictional data only.
 */
import { QueryClientProvider, onlineManager, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { cleanup, configure, render, type RenderResult } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer, type DataLayer } from '@/data/layer';
import { setModuleApi } from '@/data/module-api';
import { takeNotifications } from '@/data/notify';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { resetMockRevenue } from '@/mocks/revenue';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '../data-layer';

configure({ asyncUtilTimeout: 5000 });

export const server = setupServer(...handlers);

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user: number;
  /** Feature flags of the session; default none (Revenue has no feature gate). */
  features?: string[];
  /** Overrides the user's data classes (`dc:<class>`); default the mock user's own. */
  dataClasses?: string[];
}

export let queryClient: QueryClient;
let layer: DataLayer | undefined;
let current = 0;
const ON = ['crm.enabled'];

export function setupRevenueWorld(): void {
  beforeAll(() => {
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    server.close();
  });
  beforeEach(() => {
    sessionStorage.clear();
    resetMockState();
    resetMockRevenue();
    takeNotifications();
    signIn(0);
  });
  afterEach(() => {
    cleanup();
    layer?.dispose();
    layer = undefined;
    server.resetHandlers();
    onlineManager.setOnline(true);
    maintenanceStore.getState().setMaintenance({ read_only: false });
    endMockSession();
    sessionStore.getState().reset();
    setDataLayer(undefined);
    setModuleApi(undefined);
  });
}

export function signIn(index: number, features: string[] = ON): void {
  current = index;
  endMockSession();
  const entry = MOCK_USERS[index];
  if (!entry) throw new Error('fixture user missing');
  const mock = startMockSession(entry.user.id);
  sessionStore.getState().setSession({
    csrfToken: mock.csrfToken,
    userId: entry.user.id,
    role: entry.role,
  });
  queryClient = newQueryClient();
  layer = createDataLayer(queryClient, {
    registry: createModuleRegistry(modules),
    viewer: () => ({ role: entry.role, features }),
  });
  setDataLayer(layer);
}

/** The real route tree at `url`. */
export async function open(
  url: string,
  session: Session = { user: current },
): Promise<RenderResult & { router: ReturnType<typeof createAppRouter> }> {
  signIn(session.user, session.features ?? ON);
  const entry = MOCK_USERS[session.user];
  if (!entry) throw new Error('fixture user missing');
  const base = createDefaultShellServices();
  const shell = {
    ...base,
    api: createAppApi({ release: 'test' }),
    features: session.features ?? ON,
    user: {
      ...base.user,
      id: entry.user.id,
      name: entry.user.display_name,
      role: entry.role,
      dataClasses: session.dataClasses ?? entry.dataClasses.map((c) => `dc:${c}`),
    },
  };
  const router = createAppRouter({
    queryClient,
    shell,
    history: createMemoryHistory({ initialEntries: [url] }),
  });
  await router.load();
  const view = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { router, ...view };
}
