/**
 * The Boards screens over the real route tree and MSW's Boards handlers (BD3). A module's own
 * tests may not reach the router or the mocks, so the screen tests live here, as the Notes' do.
 * Fictional data only.
 */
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
import { sessionStore } from '@/data/session';
import { resetMockBoards } from '@/mocks/boards';
import { boardsCollabHandlers, resetMockBoardsCollab } from '@/mocks/boards-collab';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createDefaultShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '../data-layer';

/** The tab's boards collaboration client (a registered symbol: module internals stay private). */
const BOARDS_CLIENT = Symbol.for('wrapt.boards.collab-client');
function closeBoardsClient(): void {
  const holder = globalThis as { [BOARDS_CLIENT]?: { close(): void } };
  holder[BOARDS_CLIENT]?.close();
  Reflect.deleteProperty(holder, BOARDS_CLIENT);
}

export const server = setupServer(...handlers, ...boardsCollabHandlers);

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user: number;
}

export let queryClient: QueryClient;
let current = 0;

/** Registers the shared lifecycle; call once at the top of a test file. */
export function setupBoardsWorld(): void {
  beforeAll(() => {
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    server.close();
  });
  beforeEach(() => {
    sessionStorage.clear();
    resetMockState();
    resetMockBoards();
    resetMockBoardsCollab();
    takeNotifications();
    signIn(0);
  });
  afterEach(() => {
    cleanup();
    closeBoardsClient();
    resetMockBoardsCollab();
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
  setDataLayer(
    createDataLayer(queryClient, {
      registry: createModuleRegistry(modules),
      viewer: () => ({ role: entry.role, features: ['boards.enabled'] }),
    }),
  );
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
    // The peek resolves refs over HTTP, so the module's resolver answers it, not the in-process one.
    refs: createHttpRefResolver(api),
    features: ['boards.enabled'],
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
