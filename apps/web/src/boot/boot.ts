import type { Bootstrap } from '@wrapt/api-client/platform';
import type { ApiError } from '@wrapt/api-client/query';
import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { RouterProvider, type RouterHistory } from '@tanstack/react-router';
import { createElement, StrictMode, type ReactNode } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { createAppApi, type PlatformApi } from '@/data/api';
import { setModuleApi } from '@/data/module-api';
import { clearPersistedStore, type KeyValueStore } from '@/data/persistence';
import { clearClientState, sessionStore } from '@/data/session';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { createAppQueryClient } from '@/data/query-client';
import { modules as appModules } from '@/modules';
import { release as appRelease } from '@/release';
import { createAppRouter } from '@/router';
import { AppErrorBoundary } from '@/shell/frame/AppErrorBoundary';
import { moveRefusalOf } from '@/shell/move/refusal';
import { CONFIRM_PATH, isPublicPath, SETUP_PATH } from '@/shell/onboarding/public/public-paths';
import { pluginsWithScreens, type PluginScreens } from '@/shell/plugin-host/installed';
import { loadPluginScreens, type PluginLoader } from '@/shell/plugin-host/load';
import { initProjects } from '@/shell/projects/store';
import { moveLocalRecents } from '@/shell/prefs';
import { createShellServices, type ShellServices } from '@/shell/services';
import { moveStore } from '@/shell/system/move-store';
import { OutdatedClient } from '@/shell/system/OutdatedClient';
import { statusStore, type StatusStore } from '@/shell/system/status-store';
import {
  installPreloadErrorHandler,
  installSkewNavigation,
  versionStore,
  type VersionStore,
} from '@/shell/system/version-store';
import type { ModuleManifest } from '@/shell/sdk/manifest';
import { BootError } from './BootError';
import { isAuthPath, loadBootstrap, redirectToLogin } from './bootstrap';
import { browserLocation, setAppLocation, type LocationAdapter } from './location';
import { startManifestPrefetch } from './prefetch';
import { registerServiceWorker } from './register-sw';
import { applyBootstrapTheme } from './theme-sync';

/** What a boot step hands back: a wrapper for the React tree and a cleanup. */
export interface BootStepResult {
  /** Wraps the app, in step order (the last step is outermost): a persistence or realtime provider. */
  wrap?: (children: ReactNode) => ReactNode;
  /** True when `wrap` supplies the query client provider (the persistence provider does). */
  providesQueryClient?: boolean;
  dispose?: () => void;
}

/** What a step can see. Steps run in the order the sequence lists them. */
export interface BootContext {
  bootstrap: Bootstrap;
  api: PlatformApi;
  queryClient: QueryClient;
  /** Present for steps that run after the services are built. */
  services?: ShellServices;
  /** The screens of the installed plugins, when there are any. */
  plugins?: PluginScreens | undefined;
  location: LocationAdapter;
}

export type BootStep = (context: BootContext) => Promise<BootStepResult | undefined>;

export interface BootDeps {
  /** Defaults to `#root`. */
  container?: HTMLElement;
  location?: LocationAdapter;
  /** Tests: replaces the app's API. */
  api?: PlatformApi;
  /** Tests: a memory history; the app uses the browser's. */
  history?: RouterHistory;
  release?: string;
  /** Tests: the version and status stores; default the app's own. */
  version?: VersionStore;
  status?: StatusStore;
  /** Tests: the module manifests (default: the app's modules). */
  modules?: readonly ModuleManifest[];
  /** Tests: how the files of plugins are loaded (default: the browser's imports). */
  pluginLoader?: PluginLoader;
  /** Tests: the IndexedDB store the 401 cleanup empties (default: the app's `query-cache`). */
  clientStore?: KeyValueStore;
  /** Tests: replaces `fetch` for the default API. */
  fetch?: typeof fetch;
  /**
   * Extension point E2a: restore the persisted query cache (default-deny, ADR-0021 §4) and return
   * the provider that replaces `QueryClientProvider`. Runs after the query client exists and
   * before the shell services and the realtime step. A no-op today.
   */
  persistence?: BootStep;
  /**
   * Extension point E2b: create the realtime client, attach it to the query client, hold
   * `user:me` and the restored queries' topics, then `connect()`. Runs after `persistence` and
   * `createShellServices`, before the router is created. A no-op today.
   */
  realtime?: BootStep;
  /**
   * `dev:mock` only (`main.tsx` sets it): also seed the demo task board and what Loops shows on its
   * own, so journeys that boot through `boot()` keep the tests' small Tasks fixtures, a clean
   * inbox and a clean review queue (AG7b D15).
   */
  devSeed?: boolean;
}

/** What `boot` leaves behind: for tests and for the steps' later cleanup. */
export interface BootHandle {
  /** Set once the app is running; undefined while an error or sign-in screen is shown. */
  app?: { bootstrap: Bootstrap; services: ShellServices; queryClient: QueryClient };
  unmount: () => void;
}

/** A dynamic import that has settled: its value, or a failure kept for when the page is needed. */
type Loaded<T> = { ok: true; value: T } | { ok: false };

/**
 * Handles a promise at once, so a rejection never goes unhandled even when nobody awaits the
 * result (the speculative `/setup` import of a signed-in administrator).
 */
function settle<T>(promise: Promise<T>): Promise<Loaded<T>> {
  return promise.then(
    (value) => ({ ok: true as const, value }),
    () => ({ ok: false as const }),
  );
}

/** The sign-in pages load on demand (ADR-0020): a signed-in person never downloads them. */
const importPublicApp = async () => (await import('@/shell/onboarding/public/PublicApp')).PublicApp;
type PublicAppComponent = Awaited<ReturnType<typeof importPublicApp>>;
const importConfirmPage = async () =>
  (await import('@/shell/onboarding/public/PasskeyConfirmPage')).PasskeyConfirmPage;

// A moved Wrapt and a receiving one answer 410 and 503 to everything: two full pages, on demand.
const importMovedPage = async () => (await import('@/shell/move/MovedPage')).MovedPage;
const importReceivingPage = async () => (await import('@/shell/move/ReceivingPage')).ReceivingPage;

function safeReturnPath(search: string): string {
  const value = new URLSearchParams(search).get('return') ?? '/';
  return value.startsWith('/') && !value.startsWith('//') ? value : '/';
}

/**
 * The boot sequence (plan section 4.3). In order:
 *
 * 1. `mock` mode only: start the MSW worker (dynamic import, so production builds drop it).
 * 2. `mock` mode only, path `/auth/login`: render the mock sign-in page instead of the app.
 * 3. Paths `/login`, `/login/refused`, `/login/magic`, `/signup`, `/signup/confirm`, `/reset` and `/invite`
 *    (ADR-0109, ADR-0120): render the public pages with the same API, with no bootstrap, no
 *    sign-in redirect and no router; the person has no session yet. The page chunk is imported
 *    on demand, first thing for these paths (on `/setup` before the bootstrap round trip, so the
 *    first-run page does not wait for a second one). `/setup` (OS6g) asks for the
 *    bootstrap first: without a session it renders the same public pages (the first-admin form),
 *    with one it continues below (setup, resumed).
 *    `GET /api/v1/bootstrap`. 401: redirect to `/auth/login?return=…` (never from `/auth/*`).
 *    Any other failure: `BootError` with a Retry that runs this sequence again. A page chunk
 *    that fails to load also shows `BootError`, but its Retry reloads the document: these paths
 *    return before the skew handlers exist, and a removed chunk would fail again on a plain re-run.
 *    A `410 moved` bootstrap (this computer's Wrapt moved to another server, OV4f) renders
 *    `MovedPage` with the problem's `moved_to`; a `503` with `reason: "receiving"` renders
 *    `ReceivingPage`. Both are full pages from their own chunks.
 * 4. Session store (CSRF token, user id, role), then the version check: an outdated client
 *    renders `OutdatedClient`; otherwise the environment banner data and the theme (bootstrap wins).
 *    A person whose onboarding is `pending` is held on `/welcome`: the persistence and realtime
 *    steps and the manifests' prefetch are skipped (the 4401 `onboarding_required` close and the
 *    gated module calls never happen), and the page reloads when onboarding completes, so they
 *    start then.
 * 5. The screens of the installed plugins (`plugin-host/load.ts`), when the start data names any;
 *    one that does not load is replaced by a page that says so.
 *    `createAppQueryClient()`, then the `persistence` step (extension point), then
 *    `createShellServices`, then the `realtime` step (extension point), then the manifests'
 *    `prefetch` queries (started, not awaited).
 * 6. The router, the skew navigation hook, and the render; then the service worker registers
 *    (production builds only, never in `mock` mode).
 */
export async function boot(deps: BootDeps = {}): Promise<BootHandle> {
  const container = deps.container ?? document.getElementById('root');
  if (!container) throw new Error('Missing #root element');
  const location = deps.location ?? browserLocation();
  const release = deps.release ?? appRelease;
  const version = deps.version ?? versionStore;
  const status = deps.status ?? statusStore;
  setAppLocation(location);
  const root: Root = createRoot(container);
  const cleanups: (() => void)[] = [];
  const handle: BootHandle = {
    unmount: () => {
      for (const cleanup of cleanups.splice(0)) cleanup();
      root.unmount();
    },
  };
  let running = false;
  let demoSeeded = false;
  let loopsSeeded = false;

  // Any 401 (ADR-0021 §4, plan D5): drop the client's state, then sign in again. The cleanup
  // works before the data layer exists (its clear hook is registered later), so it also empties
  // the persisted cache directly, and it is awaited before the redirect.
  const clearEverything = async (): Promise<void> => {
    await clearClientState();
    await clearPersistedStore(deps.clientStore);
  };
  // True once the bootstrap succeeded; the bootstrap's own 401 is handled by `run`.
  let booted = false;
  const api =
    deps.api ??
    createAppApi({
      release,
      ...(deps.fetch ? { fetch: deps.fetch } : {}),
      onUnauthenticated: () => {
        if (!booted) return; // boot handles the 401 of bootstrap itself
        void clearEverything().then(() => redirectToLogin(location));
      },
      // Any 403 `onboarding_required` (ADR-0109): the first-run checklist is not finished.
      onOnboardingRequired: () => {
        const { pathname } = location;
        if (pathname === '/welcome' || isPublicPath(pathname) || isAuthPath(pathname)) return;
        location.replace('/welcome');
      },
    });

  setModuleApi(api); // modules send through the same transport (SDK `moduleRequest`)

  const showError = (error: ApiError | undefined, retrying: boolean, reloadDocument = false) => {
    root.render(
      createElement(BootError, {
        error,
        retrying,
        onRetry: () => {
          if (reloadDocument) location.reload();
          else void run();
        },
      }),
    );
  };

  // A page chunk that cannot load (offline, or the file left with a newer build): Retry reloads.
  const showChunkError = () => {
    showError(undefined, false, true);
  };

  const renderPublicApp = async (imported: Promise<Loaded<PublicAppComponent>>) => {
    const loaded = await imported;
    if (!loaded.ok) {
      showChunkError();
      return;
    }
    root.render(createElement(loaded.value, { api, location }));
  };

  const run = async (): Promise<void> => {
    if (running) return;
    running = true;
    try {
      // The sign-in pages' chunk starts loading before anything else (mock worker, bootstrap).
      const publicImport = isPublicPath(location.pathname) ? settle(importPublicApp()) : undefined;

      // 1 and 2: mock mode. The literal comparison is what lets production builds drop the mocks.
      if (import.meta.env.MODE === 'mock') {
        const { startMockWorker } = await import('../mocks/browser');
        await startMockWorker();
        // Tests may boot in mock mode too: their small seed belongs to the worker/test setup, so
        // only a dev session (`main.tsx`) gets the rich demo board. (`import.meta.env.VITEST` is
        // not set in Vitest's browser mode, so it cannot tell a journey from a dev session.)
        if (deps.devSeed && !demoSeeded) {
          const { seedDemoTasks } = await import('../mocks/tasks-demo');
          seedDemoTasks();
          demoSeeded = true;
        }
        // The task view's nine sample tasks (visual/task-view.visual.ts). Off by default, so the
        // board keeps its size elsewhere.
        try {
          if (localStorage.getItem('wrapt.mock.taskSamples') === '1') {
            const { seedTaskSamples } = await import('../mocks/task-samples');
            seedTaskSamples();
          }
        } catch {
          // Storage may be blocked: the demo board stays as it is.
        }
        if (deps.devSeed && !loopsSeeded) {
          const { seedLoopsDevMock } = await import('../mocks/browser');
          seedLoopsDevMock();
          loopsSeeded = true;
        }
        // Home's Jump back in (HL5): Maya's recent items, when the Home captures set
        // `wrapt.mock.homeDay`. Off by default, so the palette's recents stay empty elsewhere.
        try {
          if (localStorage.getItem('wrapt.mock.homeDay') === '1') {
            const { seedMockHomeVisits } = await import('../mocks/visits');
            seedMockHomeVisits();
          }
          // The Notes captures ask for Maya's recent and shared pages the same way (NTS-FR-08, 91).
          if (localStorage.getItem('wrapt.mock.notesDay') === '1') {
            const { seedMockNotesVisits } = await import('../mocks/visits');
            seedMockNotesVisits();
            const { seedSharedNotes } = await import('../mocks/notes');
            seedSharedNotes();
          }
          if (localStorage.getItem('wrapt.mock.notesEmpty') === '1') {
            const { emptyMockNotes } = await import('../mocks/notes');
            emptyMockNotes();
          }
        } catch {
          // Storage may be blocked: no visits are seeded.
        }
        // Visual cases ask for the CRM pricing demo state through a storage flag (visual/crm.visual.ts);
        // the state lives in the page, so a reload starts from the fixtures and seeds again.
        try {
          if (localStorage.getItem('wrapt.mock.crmPricingDemo') === '1') {
            const { seedMockPricingDemo } = await import('../mocks/crm');
            seedMockPricingDemo();
          }
        } catch {
          // Storage may be blocked: the default fixtures stay.
        }
        // Home's HL4 day (the Home captures set `wrapt.mock.homeDay`): the rows that fill
        // "Suggested for you" and Live now. Off by default, so the other captures keep the same world.
        try {
          if (localStorage.getItem('wrapt.mock.homeDay') === '1') {
            const { seedMockHomeDay } = await import('../mocks/home-day');
            seedMockHomeDay();
          }
        } catch {
          // Storage may be blocked: the default fixtures stay.
        }
        if (location.pathname === '/auth/login') {
          const { MockSignIn } = await import('../mocks/MockSignIn');
          root.render(
            createElement(MockSignIn, {
              returnTo: safeReturnPath(location.search),
              navigate: (url: string) => {
                location.assign(url);
              },
            }),
          );
          return;
        }
      }

      // The pages before sign-in: no session, so no bootstrap and no redirect to login.
      if (publicImport !== undefined && location.pathname !== SETUP_PATH) {
        await renderPublicApp(publicImport);
        return;
      }

      // 3
      const result = await loadBootstrap(api);
      if (
        result.kind === 'unauthenticated' &&
        location.pathname === SETUP_PATH &&
        publicImport !== undefined
      ) {
        await renderPublicApp(publicImport);
        return;
      }
      if (result.kind === 'unauthenticated') {
        // A cold start with a stale cookie: the previous session's storage must not survive.
        await clearEverything();
        if (!redirectToLogin(location)) {
          // Already on a sign-in page that needs the SPA (should not happen): say so.
          showError(undefined, false);
        }
        return;
      }
      if (result.kind === 'failed') {
        const refusal = moveRefusalOf(result.error.status, result.error.problem);
        if (refusal?.kind === 'moved') {
          const page = await settle(importMovedPage());
          if (!page.ok) {
            showChunkError();
            return;
          }
          root.render(
            createElement(page.value, {
              movedTo: refusal.movedTo,
              fallbackDeleteAt: refusal.fallbackDeleteAt,
              commitAcked: refusal.commitAcked,
            }),
          );
          return;
        }
        if (refusal?.kind === 'receiving') {
          const page = await settle(importReceivingPage());
          if (!page.ok) {
            showChunkError();
            return;
          }
          root.render(createElement(page.value, { location }));
          return;
        }
        showError(result.error, false);
        return;
      }
      const { bootstrap } = result;
      booted = true; // a 401 from here on (steps, prefetch, the app) clears and redirects

      // 4
      sessionStore.getState().setSession({
        csrfToken: bootstrap.csrf_token,
        userId: bootstrap.user.id,
        role: bootstrap.role,
      });
      // The passkey step-up page (OS6h, P16): a signed-in page, but a card without the shell. It
      // needs the CSRF token above, and its confirmation starts a new session, so it renders alone.
      if (location.pathname === CONFIRM_PATH) {
        const confirm = await settle(importConfirmPage());
        if (!confirm.ok) {
          showChunkError();
          return;
        }
        root.render(createElement(confirm.value, { api, location }));
        return;
      }
      // The project shell (ADR-0112): on only when `bootstrap.isolation` is true. Before the router
      // exists, so its first URL is read through the rewrite.
      initProjects(bootstrap);
      version.getState().setBootRelease(bootstrap.release);
      if (version.getState().state === 'required') {
        root.render(
          createElement(OutdatedClient, {
            onReload: () => {
              // A reload, not `assign(href)`: at a URL with a fragment that only moves to it.
              location.reload();
            },
          }),
        );
        return;
      }
      status.getState().setEnvironment({
        name: bootstrap.environment.name,
        release: bootstrap.release.version,
        data_mode: bootstrap.environment.data_mode,
      });
      applyBootstrapTheme(bootstrap);
      // OV4f: a move that already froze writes shows its banner from the first paint.
      moveStore.getState().setMove((bootstrap as Partial<Bootstrap>).move ?? { state: 'normal' });

      // 5
      const queryClient = createAppQueryClient();
      const wraps: ((children: ReactNode) => ReactNode)[] = [];
      const provided = { queryClient: false };
      const runStep = async (step: BootStep | undefined, context: BootContext) => {
        const out = await step?.(context);
        if (out?.wrap) wraps.push(out.wrap);
        if (out?.providesQueryClient) provided.queryClient = true;
        if (out?.dispose) cleanups.push(out.dispose);
      };
      // A pending person sees `/welcome` only: no plugins, no cache restore, no realtime, no prefetch.
      const pending = (bootstrap as Partial<Bootstrap>).onboarding?.state === 'pending';
      // The installed plugins (their code is not in this build). Without one nothing is loaded or
      // awaited; with one, its code is needed before the menu and the routes are made.
      const installed = pending ? [] : pluginsWithScreens(bootstrap);
      let plugins: PluginScreens | undefined;
      if (installed.length > 0) {
        plugins = await loadPluginScreens(installed, deps.modules ?? appModules, deps.pluginLoader);
      }
      const context: BootContext = { bootstrap, api, queryClient, location, plugins };
      if (!pending) await runStep(deps.persistence, context);
      const services = createShellServices(bootstrap, {
        api,
        release,
        ...(deps.modules ? { modules: deps.modules } : {}),
        plugins,
      });
      if (pending) {
        // The checklist reads through the data layer's bound queries: a plain layer, with no
        // persistence (nothing to restore or save) and no realtime.
        const layer = createDataLayer(queryClient, {
          registry: services.registry,
          viewer: () => ({ role: bootstrap.role, features: bootstrap.features }),
        });
        setDataLayer(layer);
        cleanups.push(() => {
          layer.dispose();
          setDataLayer(undefined);
        });
      } else {
        await runStep(deps.realtime, { ...context, services });
        // Recents this browser kept before they lived on the server (home-launchpad E8): posted
        // once, not awaited; a failure leaves them for the next load.
        void moveLocalRecents(services.prefs, (ref) => services.api.recordVisit(ref));
        // The manifests' `prefetch` entries start now, covered by realtime, and are not awaited.
        startManifestPrefetch(queryClient, services.registry, {
          role: bootstrap.role,
          features: bootstrap.features,
        });
      }

      // 6
      const router = createAppRouter({
        queryClient,
        shell: services,
        pluginRoutes: plugins?.routes,
        ...(deps.history ? { history: deps.history } : {}),
      });
      cleanups.push(installSkewNavigation(router, version, location));
      cleanups.push(installPreloadErrorHandler());
      let tree: ReactNode = createElement(RouterProvider, { router });
      // The plain provider goes innermost, unless a step (persistence) supplies its own.
      if (!provided.queryClient) {
        tree = createElement(QueryClientProvider, { client: queryClient }, tree);
      }
      for (const wrap of wraps) tree = wrap(tree);
      handle.app = { bootstrap, services, queryClient };
      root.render(createElement(StrictMode, null, createElement(AppErrorBoundary, null, tree)));
      registerServiceWorker(); // production builds only (ADR-0116, OS3e)
    } finally {
      running = false;
    }
  };

  await run();
  return handle;
}
