/**
 * The Meetings screens over the real route tree and MSW's Meetings handlers (CC2b G8). A module's
 * own tests may not reach the router or the mocks, so the screen tests live here, as Loops' and
 * Notes' do. Fictional data only.
 */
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
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { resetMockInbox } from '@/mocks/inbox';
import { resetMockTasks } from '@/mocks/tasks';
import { mockMeetings, resetMockMeetings } from '@/mocks/meetings';
import { resetMockRealtime, wsHandlers } from '@/mocks/realtime';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { newQueryClient } from '../data-layer';

configure({ asyncUtilTimeout: 5000 });

export const server = setupServer(...handlers, ...wsHandlers);

export const FEATURES = ['meetings.enabled', 'tasks.enabled', 'crm.enabled'];

export interface Session {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member), 4 is Omar (member). */
  user: number;
}

export let queryClient: QueryClient;
let layer: DataLayer | undefined;
let current = 0;

/** Registers the shared lifecycle; call once at the top of a test file. */
export function setupMeetingsWorld(): void {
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
    resetMockTasks();
    resetMockMeetings();
    resetMockInbox();
    takeNotifications();
    signIn(0);
  });
  afterEach(() => {
    vi.useRealTimers();
    cleanup();
    layer?.dispose();
    layer = undefined;
    server.resetHandlers();
    onlineManager.setOnline(true);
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

/** The writes the mock received whose path ends with `suffix`, newest last. */
export const writesTo = (suffix: string) =>
  mockMeetings.writes.filter((w) => w.path.endsWith(suffix));

/**
 * The calendar stands still at local noon on 2026-10-27, so Today / This week / Earlier do not
 * depend on the run, the zone or the hour. Call it before `open`; the
 * fixtures are rebuilt against it. Real timers come back in `afterEach` (see `setupMeetingsWorld`).
 */
export function freezeClock(): void {
  vi.useFakeTimers({ toFake: ['Date'] });
  vi.setSystemTime(new Date(2026, 9, 27, 12, 0));
  resetMockMeetings(Date.now());
}
