import { QueryClientProvider } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRoute,
  createRootRouteWithContext,
  createRoute,
  createRouter,
  Outlet,
  RouterProvider,
} from '@tanstack/react-router';
import type { QueryClient } from '@tanstack/react-query';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { createQueryClient } from '@/query-client';
import { release } from '@/release';
import { ShellServicesContext } from '@/shell/services';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import { AppErrorBoundary } from './AppErrorBoundary';
import { AppFrame } from './AppFrame';
import { NotFound } from './NotFound';
import { RootError } from './RootError';
import { RouteError } from './RouteError';

/** The frame needs the shell services these bespoke routers do not provide. */
function FrameWithServices() {
  return (
    <ShellServicesContext value={createFixtureServices()}>
      <AppFrame />
    </ShellServicesContext>
  );
}

const frame = vi.hoisted(() => ({ throws: false }));

vi.mock('./AppFrame', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./AppFrame')>();
  return {
    AppFrame: () => {
      if (frame.throws) throw new Error('frame exploded');
      return <actual.AppFrame />;
    },
  };
});

beforeEach(() => {
  frame.throws = false;
});

afterEach(() => {
  vi.restoreAllMocks();
});

/** For describe blocks whose tests throw on purpose: React and the router log every caught error. */
function silenceExpectedErrors() {
  beforeEach(() => {
    vi.spyOn(console, 'error').mockImplementation(() => undefined);
    // The router warns about every route error it catches; those are expected here.
    vi.spyOn(console, 'warn').mockImplementation(() => undefined);
  });
}

function Thrower(): never {
  throw new Error('child exploded');
}

describe('RootError', () => {
  it('shows the message, an error id and the release', () => {
    render(<RootError />);
    expect(screen.getByRole('heading', { name: 'Something broke' })).toBeInTheDocument();
    expect(screen.getByText(/Error id: [\w-]{6,}/)).toBeInTheDocument();
    expect(screen.getByText(`Release: ${release}`)).toBeInTheDocument();
  });

  it('keeps the same error id across re-renders', () => {
    const { rerender } = render(<RootError />);
    const first = screen.getByText(/Error id:/).textContent;
    rerender(<RootError />);
    expect(screen.getByText(/Error id:/).textContent).toBe(first);
  });

  it('falls back to a random id when crypto.randomUUID is unavailable', () => {
    vi.stubGlobal('crypto', {});
    try {
      render(<RootError />);
      expect(screen.getByText(/Error id: [\w-]{6,}/)).toBeInTheDocument();
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it('reloads the page from the Reload button', async () => {
    const reload = vi.fn();
    vi.spyOn(window, 'location', 'get').mockReturnValue({ reload } as unknown as Location);
    render(<RootError />);
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    expect(reload).toHaveBeenCalledTimes(1);
  });
});

describe('RouteError retry', () => {
  silenceExpectedErrors();

  it('re-runs a failed loader and shows the content inside the frame', async () => {
    const loader = vi.fn(() => {
      if (loader.mock.calls.length === 1) throw new Error('loader failed');
      return 'ok';
    });
    const root = createRootRouteWithContext<{ queryClient: QueryClient }>()({
      component: FrameWithServices,
      errorComponent: RootError,
      notFoundComponent: NotFound,
    });
    const page = createRoute({
      getParentRoute: () => root,
      path: '/page',
      loader,
      component: () => <p>loaded fine</p>,
    });
    const queryClient = createQueryClient();
    const router = createRouter({
      routeTree: root.addChildren([page]),
      context: { queryClient },
      history: createMemoryHistory({ initialEntries: ['/page'] }),
      defaultErrorComponent: RouteError,
    });
    render(
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('loader failed');
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('loaded fine')).toBeInTheDocument();
    expect(loader).toHaveBeenCalledTimes(2);
    expect(within(screen.getByRole('banner')).getByText('Wrapt')).toBeInTheDocument();
  });
});

describe('RouteError retry scope', () => {
  silenceExpectedErrors();

  it('re-runs only the failed match, not its parent loaders', async () => {
    const rootLoader = vi.fn(() => 'root data');
    const childLoader = vi.fn(() => {
      if (childLoader.mock.calls.length === 1) throw new Error('child loader failed');
      return 'child data';
    });
    // staleTime Infinity: with the default 0 the router would reload the root on any load.
    const root = createRootRoute({
      loader: rootLoader,
      staleTime: Infinity,
      component: () => <Outlet />,
    });
    const child = createRoute({
      getParentRoute: () => root,
      path: '/child',
      loader: childLoader,
      component: () => <p>child loaded</p>,
    });
    const router = createRouter({
      routeTree: root.addChildren([child]),
      history: createMemoryHistory({ initialEntries: ['/child'] }),
      defaultErrorComponent: RouteError,
    });
    render(<RouterProvider router={router} />);
    expect(await screen.findByRole('alert')).toHaveTextContent('child loader failed');
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('child loaded')).toBeInTheDocument();
    expect(childLoader).toHaveBeenCalledTimes(2);
    expect(rootLoader).toHaveBeenCalledTimes(1);
  });
});

describe('RouteError', () => {
  silenceExpectedErrors();

  /** RouteError calls useRouter, so it renders inside a minimal router. */
  async function renderInRouter(ui: React.ReactNode) {
    const root = createRootRoute({ component: () => ui });
    const router = createRouter({
      routeTree: root,
      history: createMemoryHistory({ initialEntries: ['/'] }),
    });
    render(<RouterProvider router={router} />);
    await screen.findByRole('alert');
  }

  it('shows the module error state with the error message', async () => {
    await renderInRouter(<RouteError error={new Error('module failed')} reset={() => undefined} />);
    expect(screen.getByRole('alert')).toHaveTextContent('module failed');
    expect(screen.getByRole('heading', { name: 'This page hit a problem' })).toBeInTheDocument();
  });

  it('calls reset on retry', async () => {
    const reset = vi.fn();
    await renderInRouter(<RouteError error={new Error('x')} reset={reset} />);
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(reset).toHaveBeenCalledTimes(1);
  });

  it('recovers from a render error on retry', async () => {
    let broken = true;
    function Flaky() {
      if (broken) throw new Error('render failed');
      return <p>rendered fine</p>;
    }
    const root = createRootRoute({ component: FrameWithServices, errorComponent: RootError });
    const page = createRoute({ getParentRoute: () => root, path: '/', component: Flaky });
    const router = createRouter({
      routeTree: root.addChildren([page]),
      history: createMemoryHistory({ initialEntries: ['/'] }),
      defaultErrorComponent: RouteError,
    });
    render(
      <QueryClientProvider client={createQueryClient()}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('render failed');
    broken = false;
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('rendered fine')).toBeInTheDocument();
  });
});

describe('error wiring', () => {
  silenceExpectedErrors();

  it('root route errorComponent: a throwing frame renders RootError', async () => {
    frame.throws = true;
    await renderApp('/');
    expect(await screen.findByRole('heading', { name: 'Something broke' })).toBeInTheDocument();
  });

  it('outer boundary: an error outside the router renders RootError', () => {
    render(
      <AppErrorBoundary>
        <Thrower />
      </AppErrorBoundary>,
    );
    expect(screen.getByRole('heading', { name: 'Something broke' })).toBeInTheDocument();
  });

  it('route wiring: a throwing route renders RouteError and the frame stays', async () => {
    const root = createRootRouteWithContext<{ queryClient: QueryClient }>()({
      component: FrameWithServices,
      errorComponent: RootError,
      notFoundComponent: NotFound,
    });
    const boom = createRoute({ getParentRoute: () => root, path: '/boom', component: Thrower });
    const queryClient = createQueryClient();
    const router = createRouter({
      routeTree: root.addChildren([boom]),
      context: { queryClient },
      history: createMemoryHistory({ initialEntries: ['/boom'] }),
      defaultErrorComponent: RouteError,
    });
    render(
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('child exploded');
    expect(within(screen.getByRole('banner')).getByText('Wrapt')).toBeInTheDocument();
    expect(screen.queryByRole('heading', { name: 'Something broke' })).not.toBeInTheDocument();
  });
});
