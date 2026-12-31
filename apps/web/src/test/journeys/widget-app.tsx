/**
 * Helpers of the data-layer browser journeys (plan 4.9, journeys 4 to 8): boot the real app in
 * `mock` mode with the persistence and realtime steps over real IndexedDB and the MSW socket, and
 * mount the widget fixture views in the booted app's query client. Fictional data only.
 */
import { createMemoryHistory } from '@tanstack/react-router';
import { QueryClientProvider } from '@tanstack/react-query';
import { render } from '@testing-library/react';
import type { ReactNode } from 'react';
import { vi } from 'vitest';
import { boot, type BootHandle } from '@/boot/boot';
import { createFakeLocation } from '@/boot/location';
import { getDataLayer } from '@/data/current';
import { createIdbStore, PERSIST_KEY } from '@/data/persistence';
import { createPersistenceStep } from '@/data/persistence-step';
import { createRealtimeStep } from '@/data/realtime';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { connectionCount, hellos, resetMockRealtime } from '@/mocks/realtime';
import { mockState, resetMockState, startMockSession } from '@/mocks/state';
import { resetMockWidgets } from '@/mocks/widgets';
import { appModulesWith } from './widget-modules';
import { createVersionStore } from '@/shell/system/version-store';
import { statusStore } from '@/shell/system/status-store';

export const MAYA = (MOCK_USERS[0] ?? never()).user.id;
export const GWEN = (MOCK_USERS[2] ?? never()).user.id;

function never(): never {
  throw new Error('mock user missing');
}

export const idb = createIdbStore();

export interface PersistedView {
  /** `JSON.stringify` of each persisted query key. */
  keys: string[];
  feedSeq: number | undefined;
  /** The whole record, for "nothing of X is stored" checks. */
  raw: string;
}

export async function readPersisted(): Promise<PersistedView> {
  const record = (await idb.get(PERSIST_KEY)) as
    | {
        client: { clientState: { queries: { queryKey: unknown[] }[] } };
        feedSeq?: number;
      }
    | undefined;
  return {
    keys: (record?.client.clientState.queries ?? []).map((q) => JSON.stringify(q.queryKey)),
    feedSeq: record?.feedSeq,
    raw: JSON.stringify(record ?? null),
  };
}

export const ENTITY_KEY = JSON.stringify(['product', 'entity', 'WG-1']);
export const LIST_KEY = JSON.stringify(['product', 'list', 'widgets']);
export const COUNTERS_KEY = JSON.stringify(['product', 'aux', 'counters']);

/**
 * The writes to IndexedDB that stopped apps still had under way. A closed page takes its unfinished
 * writes with it; an app stopped inside this page does not, and one of them could put the record of
 * the last journey back after the store was emptied for the next.
 */
const lastWrites: Promise<unknown>[] = [];

/** Mock mode on, a clean mock server, an empty IndexedDB, signed in as `userId` . */
export async function resetWorld(userId: string = MAYA): Promise<void> {
  vi.stubEnv('MODE', 'mock');
  sessionStorage.clear();
  localStorage.clear();
  resetMockState();
  resetMockWidgets();
  resetMockRealtime();
  mockState.feedSeq = 184_200;
  await Promise.all(lastWrites.splice(0));
  await idb.del(PERSIST_KEY);
  startMockSession(userId);
}

export interface WidgetApp {
  handle: BootHandle;
  location: ReturnType<typeof createFakeLocation>;
  container: HTMLElement;
  queryClient: NonNullable<BootHandle['app']>['queryClient'];
  /** Mounts a view inside the booted app's query client; unmounted with the app. */
  mount: (ui: ReactNode) => { unmount: () => void };
  unmount: () => void;
}

const live: WidgetApp[] = [];

export async function startApp(url = '/'): Promise<WidgetApp> {
  const container = document.createElement('div');
  document.body.append(container);
  // The page's own origin: the realtime URL is built from the location's host, and MSW answers it.
  const location = createFakeLocation(`${window.location.origin}${url}`);
  const handle = await boot({
    container,
    location,
    history: createMemoryHistory({ initialEntries: [url] }),
    version: createVersionStore('2026.10.23'),
    persistence: createPersistenceStep({ modules: appModulesWith() }),
    realtime: createRealtimeStep(),
  });
  const app = handle.app;
  if (!app) throw new Error('the app did not boot (is the mock session signed in?)');
  const { persistence } = getDataLayer();
  const mounted: { unmount: () => void }[] = [];
  const widgetApp: WidgetApp = {
    handle,
    location,
    container,
    queryClient: app.queryClient,
    mount: (ui) => {
      const view = render(<QueryClientProvider client={app.queryClient}>{ui}</QueryClientProvider>);
      mounted.push(view);
      return view;
    },
    unmount: () => {
      for (const view of mounted.splice(0)) view.unmount();
      handle.unmount();
      // The persister does one thing at a time: this read ends after every write before it.
      if (persistence) lastWrites.push(persistence.persister.readRecord());
      container.remove();
      live.splice(live.indexOf(widgetApp), 1);
    },
  };
  live.push(widgetApp);
  return widgetApp;
}

/** Waits for the socket's first `hello` of the current page (and its `welcome`). */
export async function connected(): Promise<void> {
  await vi.waitFor(() => {
    if (hellos.length === 0 || connectionCount() === 0) throw new Error('not connected yet');
  });
  // The welcome and the coverage ping of the first subscriptions.
  await new Promise((r) => setTimeout(r, 50));
}

export function stopAllApps(): void {
  for (const app of [...live]) app.unmount();
  sessionStore.getState().reset();
  statusStore.getState().setEnvironment(undefined);
}
