/**
 * The Threads screens over the real route tree and MSW's Threads handlers (AG6b C1 to C2). A
 * module's own tests may not reach the router or the mocks, so the screen tests live here, as the
 * Notes and Tasks ones do. Fictional data only.
 */
import type { Bootstrap } from '@wrapt/api-client/platform';
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { RealtimeProvider } from '@wrapt/api-client/realtime/react';
import { onlineManager, QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { cleanup, render, type RenderResult } from '@testing-library/react';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { setModuleApi } from '@/data/module-api';
import { takeNotifications } from '@/data/notify';
import { registryFromLayer } from '@/data/realtime';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { resetMockRealtime, wsHandlers } from '@/mocks/realtime';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { resetMockThreads } from '@/mocks/threads';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '../data-layer';

export const server = setupServer(...handlers, ...wsHandlers);

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user: number;
}

export let queryClient: QueryClient;
let layer: ReturnType<typeof createDataLayer> | undefined;
let stopRealtime: (() => void) | undefined;
/** The socket of `startRealtime`; screens that open a stream (the chat) find it by context. */
let activeSocket: RealtimeClient | undefined;
let current = 0;
const FEATURES = ['threads.enabled', 'tasks.enabled'];

/** Registers the shared lifecycle; call once at the top of a test file. */
export function setupThreadsWorld(): void {
  beforeAll(() => {
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    server.close();
  });
  beforeEach(() => {
    sessionStorage.clear();
    resetMockState();
    resetMockRealtime();
    resetMockThreads();
    takeNotifications();
    signIn(0);
  });
  afterEach(() => {
    cleanup();
    stopRealtime?.();
    stopRealtime = undefined;
    layer?.dispose();
    layer = undefined;
    onlineManager.setOnline(true);
    maintenanceStore.getState().setMaintenance({ read_only: false });
    endMockSession();
    sessionStore.getState().reset();
    setDataLayer(undefined);
    setModuleApi(undefined);
  });
}

export function signIn(index: number): void {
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
    viewer: () => ({ role: entry.role, features: FEATURES }),
  });
  setDataLayer(layer);
}

/** The production socket bridge over this world's ledger and the MSW socket. */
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

/**
 * The real route tree at `url`; `bootstrap` overrides fields of the mock bootstrap (Home's Ask), and
 * `platform` is the keyboard's (`mac` by default: `mod` is ⌘; `other`: `mod` is Ctrl).
 */
export async function open(
  url: string,
  session: Session = { user: current },
  {
    bootstrap,
    platform = 'mac',
  }: { bootstrap?: Partial<Bootstrap>; platform?: 'mac' | 'other' } = {},
): Promise<RenderResult & { router: ReturnType<typeof createAppRouter> }> {
  if (session.user !== current) signIn(session.user);
  const entry = MOCK_USERS[session.user];
  if (!entry) throw new Error('fixture user missing');
  const base = createDefaultShellServices();
  const shell = {
    ...base,
    api: createAppApi({ release: 'test' }),
    features: FEATURES,
    platform,
    user: { ...base.user, id: entry.user.id, name: entry.user.display_name, role: entry.role },
    bootstrap: { ...base.bootstrap, ...bootstrap },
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
