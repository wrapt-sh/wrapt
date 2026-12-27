/**
 * The Notes screens over the real route tree and MSW's Notes handlers (WK2b D4 to D8). A module's
 * own tests may not reach the router or the mocks, so the screen tests live here, as the Notes'
 * do. Fictional data only.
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
import { MOCK_USERS } from '@/mocks/fixtures';
import { collabHandlers, resetMockCollab } from '@/mocks/collab';
import { resetMockFiles } from '@/mocks/files';
import { handlers } from '@/mocks/handlers';
import { resetMockLinks } from '@/mocks/links';
import { resetMockNotes } from '@/mocks/notes';
import { resetMockNoteProposals } from '@/mocks/review';
import { resetMockTasks } from '@/mocks/tasks';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import { newQueryClient } from '../data-layer';
import { closeTabCollab } from './clock';

export const server = setupServer(...handlers, ...collabHandlers);

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user: number;
}

export let queryClient: QueryClient;
let current = 0;

/** Registers the shared lifecycle; call once at the top of a test file. */
export function setupNotesWorld(): void {
  beforeAll(() => {
    server.listen({ onUnhandledFrame: 'error' });
  });
  afterAll(() => {
    server.close();
  });
  beforeEach(() => {
    sessionStorage.clear();
    localStorage.clear();
    resetMockState();
    resetMockFiles();
    resetMockLinks();
    resetMockNotes();
    resetMockCollab();
    closeTabCollab();
    resetMockTasks();
    resetMockNoteProposals();
    takeNotifications();
    signIn(0);
  });
  afterEach(() => {
    cleanup();
    closeTabCollab();
    resetMockCollab();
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
      viewer: () => ({ role: entry.role, features: ['notes.enabled'] }),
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
  const shell = {
    ...base,
    // Links and comments read through the shell's API; the default services carry a stub.
    api: createAppApi({ release: 'test' }),
    features: ['notes.enabled'],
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

/** Shortens the mutation retry backoff (the app's default starts at 1 s). */
export function fastRetries(ms: number): void {
  const defaults = queryClient.getDefaultOptions();
  queryClient.setDefaultOptions({
    ...defaults,
    mutations: { ...defaults.mutations, retryDelay: ms },
  });
}

/** Opens the Agent edits panel from the page menu (UI5: the toggles left the page bar). */
export async function openAgentEdits(
  user: ReturnType<typeof import('@testing-library/user-event').default.setup>,
): Promise<void> {
  const { screen } = await import('@testing-library/react');
  await user.click(await screen.findByRole('button', { name: 'Page menu' }));
  await user.click(await screen.findByRole('menuitem', { name: 'Agent edits' }));
}
