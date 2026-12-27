/**
 * The Loops screens over the real route tree and MSW's Loops handlers (AG7b D16). A module's own
 * tests may not reach the router or the mocks, so the screen tests live here, as Notes' do. The
 * mock realtime server is available through `startLoopsRealtime()`. Fictional data only.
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
import { mockLoops, resetMockLoops } from '@/mocks/loops';
import { mockThreads } from '@/mocks/threads';
import { resetMockRealtime, wsHandlers } from '@/mocks/realtime';
import { resetMockReview, seedMockLoopProposals } from '@/mocks/review';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '../data-layer';

configure({ asyncUtilTimeout: 5000 });

export const server = setupServer(...handlers, ...wsHandlers);

export const FEATURES = ['loops.enabled'];

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user: number;
}

export let queryClient: QueryClient;
let layer: DataLayer | undefined;
let stopRealtime: (() => void) | undefined;
let current = 0;

/** Registers the shared lifecycle; call once at the top of a test file. */
export function setupLoopsWorld(): void {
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
    resetMockLoops();
    resetMockInbox();
    resetMockReview();
    seedMockLoopProposals();
    takeNotifications();
    // The VM loop's Project select reads `options.projects` (D9). The Threads mock serves the rest
    // of the options; the live projects come from its project fixtures.
    server.use(
      http.get('/api/v1/threads/options', () =>
        HttpResponse.json({
          projects: [...mockThreads.projects.values()]
            .filter((p) => !p.archived_at)
            .map((p) => ({ id: p.id, name: p.name, description: p.description, repos: p.repos })),
        }),
      ),
    );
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
export function startLoopsRealtime(): void {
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
): Promise<RenderResult & { router: ReturnType<typeof createAppRouter> }> {
  if (session.user !== current) signIn(session.user);
  const entry = MOCK_USERS[session.user];
  if (!entry) throw new Error('fixture user missing');
  const base = createDefaultShellServices();
  const api = createAppApi({ release: 'test' });
  const shell = {
    ...base,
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

/** Gives a mock loop a draft with these instructions, as `:saveDraft` would. */
export function addMockDraft(key: string, instructions: string): number {
  const loop = mockLoops.loops.get(key);
  const base = loop?.versions.find((v) => v.version === (loop.current ?? loop.draft));
  if (!loop || !base) throw new Error(`no fixture ${key}`);
  const version = Math.max(...loop.versions.map((v) => v.version)) + 1;
  loop.versions.push({
    ...structuredClone(base),
    version,
    state: 'draft',
    published_at: null,
    published_by: null,
    definition: { ...structuredClone(base.definition), instructions },
  });
  loop.draft = version;
  return version;
}

/** The writes the mock received whose path ends with `suffix`, newest last. */
export const writesTo = (suffix: string) => mockLoops.writes.filter((w) => w.path.endsWith(suffix));
