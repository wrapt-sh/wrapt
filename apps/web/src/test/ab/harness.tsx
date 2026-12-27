/**
 * The A/B screens over the real route tree and MSW's revenue handlers (DT10b). A module's
 * own tests may not reach the router or the mocks, so the screen tests live here, as Loops' do.
 * Fictional data only.
 */
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { RealtimeProvider } from '@wrapt/api-client/realtime/react';
import { QueryClientProvider, onlineManager, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { cleanup, configure, render, type RenderResult } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, vi } from 'vitest';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer, type DataLayer } from '@/data/layer';
import { setModuleApi } from '@/data/module-api';
import { takeNotifications } from '@/data/notify';
import { registryFromLayer } from '@/data/realtime';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { resetMockRealtime, wsHandlers } from '@/mocks/realtime';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { resetMockAb } from '@/mocks/ab';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '../data-layer';

configure({ asyncUtilTimeout: 5000 });

export const server = setupServer(...handlers, ...wsHandlers);

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user: number;
  /** Feature flags of the session; default none (A/B tests are gated by ab.enabled; tests turn it on in the session). */
  features?: string[];
  /** Overrides the user's data classes (`dc:<class>`); default the mock user's own. */
  dataClasses?: string[];
}

export let queryClient: QueryClient;
let layer: DataLayer | undefined;
let current = 0;
let stopRealtime: (() => void) | undefined;
let activeSocket: RealtimeClient | undefined;
const ON: string[] = ['ab.enabled'];

export function setupAbWorld(): void {
  beforeAll(() => {
    // The first test of a file loads the lazy module chunks, and CI machines are busy.
    vi.setConfig({ testTimeout: 20_000 });
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    server.close();
  });
  beforeEach(() => {
    sessionStorage.clear();
    resetMockState();
    resetMockAb();
    resetMockRealtime();
    takeNotifications();
    signIn(0);
  });
  afterEach(() => {
    cleanup();
    stopRealtime?.();
    stopRealtime = undefined;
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

/** The production socket bridge over this world's ledger and the MSW socket (as Threads' tests do). */
export function startRealtime(): void {
  const active = layer;
  if (!active) throw new Error('signIn first');
  const socket = new RealtimeClient({
    url: `${location.origin.replace(/^http/, 'ws')}/api/v1/ws`,
    client: 'web/2026.10.25',
  });
  const attachment = attachToQueryClient(active.queryClient, socket, registryFromLayer(active), {
    pending: {
      isPendingOrRecent: (key) => active.ledger.isPendingOrRecent(key),
      hasPending: (ref) => active.ledger.hasPending(ref),
    },
    writeEntity: (ref, data) => active.ledger.applyServer(ref, data, active.generation.current()),
    invalidate: (filters) => active.readEpochs.invalidate(filters),
  });
  const off = active.ledger.onSettled((ref) => {
    attachment.settled(ref);
  });
  socket.connect();
  activeSocket = socket;
  stopRealtime = () => {
    activeSocket = undefined;
    off();
    attachment.detach();
    socket.stop();
  };
}

/** The real route tree at `url`. */
export async function open(
  url: string,
  session: Session = { user: current },
): Promise<RenderResult & { router: ReturnType<typeof createAppRouter> }> {
  if (!activeSocket) signIn(session.user, session.features ?? ON);
  const entry = MOCK_USERS[session.user];
  if (!entry) throw new Error('fixture user missing');
  const base = createDefaultShellServices();
  const api = createAppApi({ release: 'test' });
  // The task drawer's own queries go through the module API, as they do in the shipped app.
  setModuleApi(api);
  const shell = {
    ...base,
    api,
    refs: createHttpRefResolver(api),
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
  const app = (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
  const view = render(
    activeSocket ? <RealtimeProvider client={activeSocket}>{app}</RealtimeProvider> : app,
  );
  return { router, ...view };
}
