import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { auxKey } from '@wrapt/api-client/query';
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterContextProvider,
} from '@tanstack/react-router';
import { useEffect, useState, type ReactNode } from 'react';
import type { Person } from '@/shell/sdk';
import { storyViewer } from './story-data';

export const storyTeammate: Person = {
  id: 'person-2',
  handle: '@tom',
  display_name: 'Tom Becker',
  avatar_url: null,
  active: true,
};

/** The real directory SDK with a cached person in isolated presentation tests and stories. */
export function TaskPeopleProvider({ children }: { children: ReactNode }) {
  const [state] = useState(() => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    client.setQueryData(auxKey('shell', 'person', { id: storyTeammate.id }), storyTeammate);
    const router = createRouter({
      routeTree: createRootRoute(),
      history: createMemoryHistory({ initialEntries: ['/'] }),
      context: {
        shell: {
          user: { ...storyViewer, handle: '@maya' },
          api: {},
        },
      },
    });
    return { client, router };
  });
  useEffect(
    () => () => {
      state.client.clear();
    },
    [state],
  );
  return (
    <QueryClientProvider client={state.client}>
      <RouterContextProvider router={state.router}>{children}</RouterContextProvider>
    </QueryClientProvider>
  );
}
