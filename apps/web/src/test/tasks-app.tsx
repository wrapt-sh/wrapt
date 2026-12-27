import { generateNKeysBetween } from 'fractional-indexing';
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { QueryClientProvider, onlineManager } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { cleanup, configure, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { createAppApi } from '@/data/api';
import { createDataLayer } from '@/data/layer';
import { registryFromLayer } from '@/data/realtime';
import { setDataLayer } from '@/data/current';
import { setModuleApi } from '@/data/module-api';
import { sessionStore } from '@/data/session';
import { takeNotifications } from '@/data/notify';
import { handlers } from '@/mocks/handlers';
import { MOCK_USERS } from '@/mocks/fixtures';
import { mockTasks, resetMockTasks } from '@/mocks/tasks';
import { resetMockRealtime } from '@/mocks/realtime';
import { resetMockState, startMockSession, endMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { usePaletteStore } from '@/shell/palette/store';
import { maintenanceStore } from '@/shell/system/maintenance-store';
import type { Task, TaskQueryRequest } from '@wrapt/api-client/platform';
import type { Role } from '@/shell/sdk';
import { newQueryClient } from './data-layer';

// Never shorter than what the project's setup file asks for (setup.browser.ts).
configure((current) => ({ asyncUtilTimeout: Math.max(current.asyncUtilTimeout, 5000) }));
export { handlers, mockTasks };

let activeLayer: ReturnType<typeof createDataLayer> | undefined;
let stopRealtime: (() => void) | undefined;
let activeFeatures: readonly string[] = ['tasks.enabled'];

export function tasksWorld(features: readonly string[] = ['tasks.enabled']) {
  activeFeatures = features;
  sessionStorage.clear();
  localStorage.clear();
  resetMockState();
  resetMockTasks();
  resetMockRealtime();
  takeNotifications();
  usePaletteStore.setState({ open: false, invoker: null });
  const user = MOCK_USERS[0];
  if (!user) throw new Error('Missing fixture user');
  const session = startMockSession(user.user.id);
  sessionStore
    .getState()
    .setSession({ csrfToken: session.csrfToken, userId: user.user.id, role: 'admin' });
  const queryClient = newQueryClient();
  activeLayer = createDataLayer(queryClient, {
    registry: createModuleRegistry(modules),
    viewer: () => ({ role: 'admin', features }),
  });
  setDataLayer(activeLayer);
  return queryClient;
}

export function stopTasksWorld() {
  cleanup();
  stopRealtime?.();
  stopRealtime = undefined;
  activeLayer?.dispose();
  activeLayer?.queryClient.clear();
  activeLayer = undefined;
  onlineManager.setOnline(true);
  maintenanceStore.getState().setMaintenance({ read_only: false });
  endMockSession();
  sessionStore.getState().reset();
  setDataLayer(undefined);
  setModuleApi(undefined);
}

/** The production socket bridge over the task world's ledger and the MSW socket. */
export function startTasksRealtime() {
  const layer = activeLayer;
  if (!layer) throw new Error('Call tasksWorld first');
  const socket = new RealtimeClient({
    url: `${location.origin.replace(/^http/, 'ws')}/api/v1/ws`,
    client: 'web/2026.10.24',
  });
  const attachment = attachToQueryClient(layer.queryClient, socket, registryFromLayer(layer), {
    pending: {
      isPendingOrRecent: (key) => layer.ledger.isPendingOrRecent(key),
      hasPending: (ref) => layer.ledger.hasPending(ref),
    },
    writeEntity: (ref, data) => layer.ledger.applyServer(ref, data, layer.generation.current()),
    invalidate: (filters) => layer.readEpochs.invalidate(filters),
  });
  const off = layer.ledger.onSettled((ref) => {
    attachment.settled(ref);
  });
  socket.connect();
  stopRealtime = () => {
    off();
    attachment.detach();
    socket.stop();
  };
}

export async function openTasks(
  url = '/tasks',
  queryClient = tasksWorld(),
  withShellApi = false,
  role: Role = 'admin',
) {
  const api = createAppApi({ release: '2026.10.24' });
  if (withShellApi) setModuleApi(api);
  const router = createAppRouter({
    queryClient,
    shell: {
      ...createDefaultShellServices(),
      features: activeFeatures,
      ...(withShellApi ? { api, refs: createHttpRefResolver(api) } : {}),
      platform: 'mac',
      user: { id: MOCK_USERS[0]?.user.id ?? '', name: 'Maya Lind', handle: '@maya', role },
    },
    history: createMemoryHistory({ initialEntries: [url] }),
  });
  await router.load();
  const result = render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  return { container: result.container, unmount: result.unmount, router, queryClient };
}

/** Summary-only responses still come from the real mock handler. */
/**
 * Opens the context menu of a task's card or row the way a user does, by right-click, and waits
 * for the menu. The card and the row both carry `data-task-key`.
 */
export async function openTaskMenu(key: string): Promise<HTMLElement> {
  const target = await waitFor(() => {
    const element = document.querySelector(`[data-task-key="${key}"]`);
    if (!element) throw new Error(`No card or row for ${key}`);
    return element;
  });
  fireEvent.contextMenu(target);
  return screen.findByRole('menu');
}

export function seedTaskRows(count: number, patch: Partial<Task> = {}) {
  const template = mockTasks.items.get('T-1');
  if (!template) throw new Error('Missing task fixture');
  mockTasks.items.clear();
  mockTasks.relations.clear();
  const ranks = generateNKeysBetween(null, null, count);
  for (let n = 1; n <= count; n++) {
    const key = `T-${String(n)}`;
    mockTasks.items.set(key, {
      ...structuredClone(template),
      id: `0192f3a1-0000-7000-8000-${String(n).padStart(12, '0')}`,
      key,
      ref: key,
      number: n,
      title: `Task ${String(n)}`,
      status: 'todo',
      status_category: 'unstarted',
      rank: ranks[n - 1] ?? 'a0',
      assignee_id: MOCK_USERS[0]?.user.id ?? null,
      priority: 'medium',
      parent: null,
      children: { total: 0, done: 0 },
      ...patch,
    });
  }
  mockTasks.nextNumber = count + 1;
}

export const queryBodies = (requests: TaskQueryRequest[]) => (request: Request) => {
  if (new URL(request.url).pathname === '/api/v1/tasks:query')
    void request
      .clone()
      .json()
      .then((body: TaskQueryRequest) => requests.push(body));
};
