/**
 * The CRM screens over the real route tree and MSW's CRM handlers (CC4b). A module's own tests may
 * not reach the router or the mocks, so the screen tests live here, as Notes' and Loops' do. The
 * mock realtime server is available through `startCrmRealtime()`. Fictional data only.
 */
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { onlineManager, QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { cleanup, configure, render, type RenderResult } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer, type DataLayer } from '@/data/layer';
import { setModuleApi } from '@/data/module-api';
import { takeNotifications } from '@/data/notify';
import { registryFromLayer } from '@/data/realtime';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { resetMockInbox } from '@/mocks/inbox';
import { mockCrm, resetMockCrm } from '@/mocks/crm';
import { resetMockRealtime, wsHandlers } from '@/mocks/realtime';
import { resetMockReview } from '@/mocks/review';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import type { ModuleManifest } from '@/shell/sdk';
import { createAppRouter } from '@/router';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { mockBootstrap } from '@/shell/mocks/user';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '../data-layer';

configure({ asyncUtilTimeout: 5000 });

export const server = setupServer(...handlers, ...wsHandlers);

export const FEATURES = ['crm.enabled'];

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user: number;
}

export let queryClient: QueryClient;
let layer: DataLayer | undefined;
let stopRealtime: (() => void) | undefined;
let current = 0;

/** Registers the shared lifecycle; call once at the top of a test file. */
export function setupCrmWorld(): void {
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
    resetMockCrm();
    resetMockInbox();
    resetMockReview();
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
    resetProjects();
  });
}

/** The one project of the workspace (isolation off) with `currency`: what the CRM reads (CP3a). */
export function setProjectCurrency(currency: string): void {
  initProjects({
    ...mockBootstrap,
    isolation: false,
    projects: [
      {
        id: '019a0000-0000-7000-8000-0000000000a1',
        slug: 'default',
        name: 'Default',
        currency,
        role: 'admin',
        modules: [{ id: 'crm', enabled: true }],
      },
    ],
  });
  // The CRM reads the project's currency live; answer with the same one.
  server.use(http.get('/api/v1/projects/:slug', () => HttpResponse.json({ currency })));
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
export function startCrmRealtime(): void {
  if (!layer) throw new Error('sign in first');
  const active = layer;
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
  stopRealtime = () => {
    off();
    attachment.detach();
    socket.stop();
  };
}

/** The real route tree at `url`. */
export async function open(
  url: string,
  session: Session = { user: current },
  /** Modules the app would also have enabled, for the links one module draws to another's screens. */
  extraModules: readonly ModuleManifest[] = [],
): Promise<RenderResult & { router: ReturnType<typeof createAppRouter> }> {
  if (session.user !== current) signIn(session.user);
  const entry = MOCK_USERS[session.user];
  if (!entry) throw new Error('fixture user missing');
  const base = createDefaultShellServices();
  const api = createAppApi({ release: 'test' });
  const shell = {
    ...base,
    ...(extraModules.length === 0
      ? {}
      : {
          registry: createModuleRegistry([
            ...modules.filter((m) => !extraModules.some((extra) => extra.id === m.id)),
            ...extraModules,
          ]),
        }),
    api,
    // The running app's resolver, over the MSW refs handlers, so a peek of L-6 or of a run works.
    refs: createHttpRefResolver(api),
    features: FEATURES,
    user: { ...base.user, id: entry.user.id, name: entry.user.display_name, role: entry.role },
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

/** The writes the CRM mock received whose path ends with `suffix`, newest last. */
export const writesTo = (suffix: string) => mockCrm.writes.filter((w) => w.path.endsWith(suffix));
