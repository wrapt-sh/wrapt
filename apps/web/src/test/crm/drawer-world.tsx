/**
 * The drawer and dialog stories (CC4b P3): the same mock world as `story-world.tsx`, with the
 * shell resolving refs over HTTP like the running app, so `?peek=C-n` finds the company.
 * Fictional data only.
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
import { resetMockCrm } from '@/mocks/crm';
import { resetMockReview } from '@/mocks/review';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createHttpRefResolver } from '@/shell/refs/http-resolver';
import { createDefaultShellServices } from '@/shell/services';
import { newQueryClient } from '../data-layer';

export interface DrawerWorldOptions {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user?: number;
  /** Changes the mock world before the app renders (move a deal, add a company, …). */
  setup?: () => void;
}

// The next action's task chip resolves its title through Tasks, so the viewer sees Tasks too.
const FEATURES = ['crm.enabled', 'tasks.enabled'];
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

function createWorld({ user = 0, setup }: DrawerWorldOptions): World {
  const entry = MOCK_USERS[user];
  if (!entry) throw new Error('fixture user missing');
  globalThis.fetch = mockFetch;
  resetMockState();
  resetMockCrm();
  resetMockReview();
  setup?.();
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
      viewer: () => ({ role: entry.role, features: FEATURES }),
    }),
  );
  const base = createDefaultShellServices();
  const api = createAppApi({ release: 'story' });
  const shell = {
    ...base,
    api,
    refs: createHttpRefResolver(api),
    features: FEATURES,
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
      sessionStore.getState().reset();
      setDataLayer(undefined);
      setModuleApi(undefined);
      globalThis.fetch = realFetch;
    },
  };
}

function App({ world, url }: { world: World; url: string }) {
  const [router] = useState(() => world.render(url));
  useEffect(() => world.dispose, [world]);
  return (
    <QueryClientProvider client={world.queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}

function WorldHost({ url, options }: { url: string; options: DrawerWorldOptions }) {
  const [world] = useState(() => createWorld(options));
  return <App world={world} url={url} />;
}

/**
 * Renders the real route tree at `url` over a fresh mock world. The world is built in the story's
 * first render and lasts until the story unmounts.
 */
export function withDrawerWorld(url: string, options: DrawerWorldOptions = {}): Decorator {
  return () => <WorldHost url={url} options={options} />;
}
