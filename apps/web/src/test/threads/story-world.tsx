/**
 * Stories of the Threads screens over the real route tree. Storybook has no service worker, so the
 * mock handlers (`@/mocks/handlers`, the same ones `dev:mock` and the screen tests use) answer
 * `fetch` in process through MSW's `getResponse`, and the page body talks to the collaboration
 * test server over its in-memory sockets. Fictional data only.
 */
import type { Decorator } from '@storybook/react-vite';
import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { getResponse } from 'msw';
import { useEffect, useState } from 'react';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { setModuleApi } from '@/data/module-api';
import { sessionStore } from '@/data/session';
import { MOCK_USERS } from '@/mocks/fixtures';
import { handlers } from '@/mocks/handlers';
import { mockThreads, resetMockThreads } from '@/mocks/threads';
import { resetMockRealtime } from '@/mocks/realtime';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { mockBootstrap } from '@/shell/mocks/user';
import { initProjects, resetProjects } from '@/shell/projects/store';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { newQueryClient } from '../data-layer';

export interface ThreadsWorldOptions {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user?: number;
  /** Changes the mock world before the app renders (trash a page, add a proposal, …). */
  setup?: () => void;
}

const realFetch = globalThis.fetch.bind(globalThis);
/** `fetch` answered by the mock handlers; anything they do not know goes to the network. */
const mockFetch: typeof fetch = async (input, init) => {
  const request = new Request(
    typeof input === 'string' || input instanceof URL
      ? new URL(String(input), location.href)
      : input,
    init,
  );
  const response = await getResponse(handlers, request);
  return response ?? realFetch(request);
};

interface World {
  queryClient: QueryClient;
  render: (url: string) => ReturnType<typeof createAppRouter>;
  dispose: () => void;
}

function createWorld({ user = 0, setup }: ThreadsWorldOptions): World {
  const entry = MOCK_USERS[user];
  if (!entry) throw new Error('fixture user missing');
  globalThis.fetch = mockFetch;
  resetMockState();
  resetMockRealtime();
  resetMockThreads();
  setup?.();
  // The shell's current project (isolation off: the one Default project), as the app boots it.
  initProjects(mockBootstrap);
  const mock = startMockSession(entry.user.id);
  sessionStore.getState().setSession({
    csrfToken: mock.csrfToken,
    userId: entry.user.id,
    role: entry.role,
  });
  const queryClient = newQueryClient();
  setDataLayer(
    createDataLayer(queryClient, {
      registry: createModuleRegistry(modules),
      viewer: () => ({ role: entry.role, features: ['threads.enabled'] }),
    }),
  );
  const base = createDefaultShellServices();
  const shell = {
    ...base,
    api: createAppApi({ release: 'story' }),
    features: ['threads.enabled'],
    user: { ...base.user, id: entry.user.id, name: entry.user.display_name, role: entry.role },
  };
  return {
    queryClient,
    render: (url) =>
      createAppRouter({
        queryClient,
        shell,
        history: createMemoryHistory({ initialEntries: [url] }),
      }),
    dispose: () => {
      endMockSession();
      resetProjects();
      sessionStore.getState().reset();
      setDataLayer(undefined);
      setModuleApi(undefined);
      globalThis.fetch = realFetch;
    },
  };
}

function App({ world, url }: { world: World; url: string }) {
  const [router] = useState(() => world.render(url));
  return (
    <QueryClientProvider client={world.queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}

/** The mock thread `key`, for `setup`. */
export function mockThread(key: string) {
  const found = mockThreads.threads.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found.thread;
}

/**
 * Renders the real route tree at `url` over a fresh mock world. The world is built in the story's
 * first render and lasts until the story unmounts.
 */
export function withThreadsWorld(url: string, options: ThreadsWorldOptions = {}): Decorator {
  return () => <WorldHost url={url} options={options} />;
}

function WorldHost({ url, options }: { url: string; options: ThreadsWorldOptions }) {
  const [world] = useState(() => createWorld(options));
  return <Disposer world={world} url={url} />;
}

function Disposer({ world, url }: { world: World; url: string }) {
  useEffect(() => world.dispose, [world]);
  return <App world={world} url={url} />;
}
