/**
 * Stories of the Meetings screens (CC2b G9) over the real route tree. Storybook has no service worker, so the
 * mock handlers (`@/mocks/handlers`, the same ones `dev:mock` and the screen tests use) answer
 * `fetch` in process through MSW's `getResponse`. Fictional data only.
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
import { resetMockInbox } from '@/mocks/inbox';
import { resetMockMeetings } from '@/mocks/meetings';
import { resetMockTasks } from '@/mocks/tasks';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { newQueryClient } from '../data-layer';

export interface MeetingsWorldOptions {
  /** Index into `MOCK_USERS`: 0 is Maya (admin), 1 is Tom (member). */
  user?: number;
  /** Changes the mock world before the app renders . */
  setup?: () => void;
}

const FEATURES = ['meetings.enabled', 'tasks.enabled'];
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

function createWorld({ user = 0, setup }: MeetingsWorldOptions): World {
  const entry = MOCK_USERS[user];
  if (!entry) throw new Error('fixture user missing');
  globalThis.fetch = mockFetch;
  resetMockState();
  resetMockTasks();
  resetMockMeetings();
  resetMockInbox();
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
  const shell = {
    ...base,
    api: createAppApi({ release: 'story' }),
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

function WorldHost({ url, options }: { url: string; options: MeetingsWorldOptions }) {
  const [world] = useState(() => createWorld(options));
  return <App world={world} url={url} />;
}

/**
 * Renders the real route tree at `url` over a fresh mock world. The world is built in the story's
 * first render and lasts until the story unmounts.
 */
export function withMeetingsWorld(url: string, options: MeetingsWorldOptions = {}): Decorator {
  return () => <WorldHost url={url} options={options} />;
}
