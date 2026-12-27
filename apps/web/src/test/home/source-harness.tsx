/**
 * Home's module sources over the mocks (plan E9, E10; HL4): renders one module's headless
 * `homeSuggestions` or `homeLive` source the way Home mounts it, with the shell services, a router
 * (the SDK's `useCurrentUser` reads its context), the session of a fixture user and the realtime
 * bridge on request, and records what the source reports. Each source's rules are tested over this;
 * Home's ranking, cards and rows are tested in `shell/home/`. Fictional data only.
 */
import { attachToQueryClient, RealtimeClient } from '@wrapt/api-client/realtime';
import { RealtimeProvider } from '@wrapt/api-client/realtime/react';
import { onlineManager, QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRouteWithContext,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { act, cleanup, render } from '@testing-library/react';
import { setupServer } from 'msw/node';
import {
  Component,
  Suspense,
  useSyncExternalStore,
  type ComponentType,
  type ReactNode,
} from 'react';
import { afterAll, afterEach, beforeAll, beforeEach } from 'vitest';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { setModuleApi } from '@/data/module-api';
import { registryFromLayer } from '@/data/realtime';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { resetMockRealtime, wsHandlers } from '@/mocks/realtime';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createModuleRegistry } from '@/shell/registry';
import type { HomeSourceClock, ModuleId } from '@/shell/sdk';
import { mockBootstrap } from '@/shell/mocks/user';
import { ShellServicesContext, type ShellServices } from '@/shell/services';
import { createFixtureServices } from '../fixtures/services';
import { newQueryClient } from '../data-layer';

export const server = setupServer(...handlers, ...wsHandlers);

/**
 * The day the source tests use (Tuesday 2026-10-20 in Berlin). The mocks read the real
 * `Date.now()`, so a test freezes the clock on that day before the mocks are reset
 * (`vi.useFakeTimers({ toFake: ['Date'] })`, `vi.setSystemTime(...)`).
 */
export const TODAY: HomeSourceClock = { today: '2026-10-20', timeZone: 'Europe/Berlin' };

/** Registers the shared lifecycle; call once at the top of a test file. */
export function setupSourceWorld(): void {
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
    resetMockRealtime();
  });
  afterEach(() => {
    cleanup();
    stop?.();
    stop = undefined;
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

let layer: ReturnType<typeof createDataLayer> | undefined;
let stop: (() => void) | undefined;

/** What a source reported, and a way to wait for the next report. */
export interface SourceRun<T> {
  /** Every report, oldest first. */
  readonly reports: (readonly T[])[];
  /** The last report; `undefined` before the first. */
  last(): readonly T[] | undefined;
  /** What the last report said runs (Live now's `running`); `undefined` when it did not say. */
  running(): number | undefined;
  /** Whether the source threw (its data could not be read). */
  failed(): boolean;
  queryClient: QueryClient;
  /** Renders the source again with another clock. */
  rerender(clock: Partial<HomeSourceClock>): void;
}

interface SourceProps<T> extends HomeSourceClock {
  report: (items: readonly T[], running?: number) => void;
}

export interface RenderSourceOptions {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user?: number;
  clock?: Partial<HomeSourceClock>;
  /** The features the viewer has (default: every module's). */
  features?: readonly string[];
  /** Attach the realtime bridge over the mock socket, so collection changes refetch. */
  realtime?: boolean;
}

class Catch extends Component<{ children: ReactNode; onError: () => void }, { failed: boolean }> {
  override state = { failed: false };
  static getDerivedStateFromError() {
    return { failed: true };
  }
  override componentDidCatch(): void {
    this.props.onError();
  }
  override render() {
    return this.state.failed ? null : this.props.children;
  }
}

/** The manifest's source of `module` (`homeSuggestions` or `homeLive`). */
export function sourceOf(
  module: ModuleId,
  slot: 'homeSuggestions' | 'homeLive',
): ComponentType<SourceProps<never>> {
  const manifest = modules.find((m) => m.id === module) as
    (Record<string, unknown> & { id: string }) | undefined;
  const source = manifest?.[slot] as ComponentType<SourceProps<never>> | undefined;
  if (!source) throw new Error(`${module} has no ${slot}`);
  return source;
}

/**
 * Mounts `Source` (a manifest's `homeSuggestions` or `homeLive`) as the signed-in fixture user and
 * records its reports. Wait for a report with `await waitFor(() => expect(run.last())...)`.
 */
export async function renderSource<T>(
  Source: ComponentType<SourceProps<T>> | ComponentType<SourceProps<never>>,
  options: RenderSourceOptions = {},
): Promise<SourceRun<T>> {
  const index = options.user ?? 0;
  const entry = MOCK_USERS[index];
  if (!entry) throw new Error('fixture user missing');
  const mock = startMockSession(entry.user.id);
  sessionStore.getState().setSession({
    csrfToken: mock.csrfToken,
    userId: entry.user.id,
    role: entry.role,
  });
  const features = options.features ?? mockBootstrap.features;
  const queryClient = newQueryClient();
  const registry = createModuleRegistry(modules);
  layer = createDataLayer(queryClient, {
    registry,
    viewer: () => ({ role: entry.role, features }),
  });
  setDataLayer(layer);
  let socket: RealtimeClient | undefined;
  if (options.realtime) socket = startRealtime(layer);

  const services: ShellServices = {
    ...createFixtureServices({
      role: entry.role,
      userId: entry.user.id,
      features,
      modules,
    }),
    user: {
      id: entry.user.id,
      name: entry.user.display_name,
      handle: entry.user.handle,
      role: entry.role,
    },
  };

  const reports: (readonly T[])[] = [];
  let running: number | undefined;
  let threw = false;
  // The clock is a tiny store, so `rerender` draws the source again with another day.
  let clock: HomeSourceClock = { ...TODAY, ...options.clock };
  const listeners = new Set<() => void>();
  const subscribe = (listener: () => void) => {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  };
  const report = (items: readonly T[], count?: number) => {
    reports.push(items);
    running = count;
  };
  const Mounted = Source as ComponentType<SourceProps<T>>;
  function Host() {
    const now = useSyncExternalStore(subscribe, () => clock);
    return (
      <Catch
        onError={() => {
          threw = true;
        }}
      >
        <Suspense fallback={null}>
          <Mounted report={report} today={now.today} timeZone={now.timeZone} />
        </Suspense>
      </Catch>
    );
  }
  const root = createRootRouteWithContext<{ shell: ShellServices }>()({
    component: () => (
      <ShellServicesContext value={services}>
        <Host />
      </ShellServicesContext>
    ),
  });
  const router = createRouter({
    routeTree: root.addChildren([createRoute({ getParentRoute: () => root, path: '/' })]),
    context: { shell: services },
    history: createMemoryHistory({ initialEntries: ['/'] }),
  });
  await router.load();
  const app = (
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
  render(socket ? <RealtimeProvider client={socket}>{app}</RealtimeProvider> : app);
  return {
    reports,
    last: () => reports.at(-1),
    running: () => running,
    failed: () => threw,
    queryClient,
    rerender: (next) => {
      act(() => {
        clock = { ...clock, ...next };
        for (const listener of listeners) listener();
      });
    },
  };
}

/** The production socket bridge over this world's ledger and the MSW socket (as Threads' harness). */
function startRealtime(active: ReturnType<typeof createDataLayer>): RealtimeClient {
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
  stop = () => {
    off();
    attachment.detach();
    socket.stop();
  };
  return socket;
}
