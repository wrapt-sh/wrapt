/**
 * Stories of the Notes screens over the real route tree. Storybook has no service worker, so the
 * mock handlers (`@/mocks/handlers`, the same ones `dev:mock` and the screen tests use) answer
 * `fetch` in process through MSW's `getResponse`, and the page body talks to the collaboration
 * test server over its in-memory sockets. Fictional data only.
 */
import type { Decorator } from '@storybook/react-vite';
import { QueryClientProvider, type QueryClient } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { createCollabClient } from '@wrapt/editor/provider';
import { getResponse } from 'msw';
import { useState } from 'react';
import { createAppApi } from '@/data/api';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { setModuleApi } from '@/data/module-api';
import { sessionStore } from '@/data/session';
import { getCollabServer, resetMockCollab } from '@/mocks/collab';
import { MOCK_USERS } from '@/mocks/fixtures';
import { resetMockFiles } from '@/mocks/files';
import { handlers } from '@/mocks/handlers';
import { resetMockLinks } from '@/mocks/links';
import { mockNotes, resetMockNotes } from '@/mocks/notes';
import { resetMockNoteProposals } from '@/mocks/review';
import { resetMockTasks } from '@/mocks/tasks';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { modules } from '@/modules';
import { createAppRouter } from '@/router';
import { createModuleRegistry } from '@/shell/registry';
import { createDefaultShellServices } from '@/shell/services';
import { newQueryClient } from '../data-layer';

const COLLAB_CLIENT = Symbol.for('wrapt.notes.collab-client');
type Holder = { [COLLAB_CLIENT]?: { close(): void } | undefined };

export interface NotesWorldOptions {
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

function createWorld({ user = 0, setup }: NotesWorldOptions): World {
  const entry = MOCK_USERS[user];
  if (!entry) throw new Error('fixture user missing');
  globalThis.fetch = mockFetch;
  resetMockState();
  resetMockFiles();
  resetMockLinks();
  resetMockNotes();
  resetMockCollab();
  resetMockTasks();
  resetMockNoteProposals();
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
      viewer: () => ({ role: entry.role, features: ['notes.enabled'] }),
    }),
  );
  // The tab's one collaboration client, over the test server instead of a network socket.
  const holder = globalThis as unknown as Holder;
  holder[COLLAB_CLIENT]?.close();
  holder[COLLAB_CLIENT] = createCollabClient({
    url: '/api/v1/collab',
    WebSocket: getCollabServer().socketFactory(entry.user.id),
    // A dropped socket stays down for the length of a story.
    backoff: { baseMs: 60_000, maxMs: 60_000, jitter: 0 },
  });
  const base = createDefaultShellServices();
  const shell = {
    ...base,
    api: createAppApi({ release: 'story' }),
    features: ['notes.enabled'],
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
      holder[COLLAB_CLIENT]?.close();
      holder[COLLAB_CLIENT] = undefined;
      resetMockCollab();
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
  return (
    <QueryClientProvider client={world.queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>
  );
}

/** The mock page `key` of a note, for `setup`. */
export function mockNote(key: string) {
  const found = mockNotes.notes.get(key);
  if (!found) throw new Error(`no fixture ${key}`);
  return found;
}

/**
 * Renders the real route tree at `url` over a fresh mock world. The world is built in the story's
 * first render and lasts until the story unmounts.
 */
export function withNotesWorld(url: string, options: NotesWorldOptions = {}): Decorator {
  return () => <WorldHost url={url} options={options} />;
}

function WorldHost({ url, options }: { url: string; options: NotesWorldOptions }) {
  const [world] = useState(() => createWorld(options));
  return <Disposer world={world} url={url} />;
}

import { useEffect } from 'react';
function Disposer({ world, url }: { world: World; url: string }) {
  useEffect(() => world.dispose, [world]);
  return <App world={world} url={url} />;
}
