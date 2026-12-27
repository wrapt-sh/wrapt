import type { UserSummary } from '@wrapt/api-client/platform';
import { createMockRealtimeServer } from '@wrapt/api-client/realtime/testing';
import { QueryClientProvider } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { cleanup, render, type RenderResult } from '@testing-library/react';
import type { ReactNode } from 'react';
import { afterEach } from 'vitest';
import { createAppApi } from '@/data/api';
import { createFakeLocation } from '@/boot/location';
import { getDataLayer, setDataLayer } from '@/data/current';
import { createMemoryStore } from '@/data/persistence';
import { createPersistenceStep } from '@/data/persistence-step';
import { createRealtimeStep } from '@/data/realtime';
import { createDefaultShellServices } from '@/shell/services';
import { mockBootstrap } from '@/shell/mocks/user';
import { userFromBootstrap } from '@/shell/user';
import { deferred, newQueryClient } from '@/test/data-layer';

export const tom: UserSummary = {
  id: '0192f3a0-0000-7000-8000-000000000002',
  handle: '@tom',
  display_name: 'Tom Becker',
  avatar_url: null,
  active: true,
};
export const ines: UserSummary = {
  ...tom,
  id: '0192f3a0-0000-7000-8000-000000000004',
  handle: '@ines',
  display_name: 'Ines Moreau',
};
export const systemId = '00000000-0000-7000-8000-000000000001';

/** An abort-ignoring transport makes late pre-purge answers observable to the tests. */
export class PeopleRest {
  people: UserSummary[] = [tom, ines];
  requests: Request[] = [];
  hold = false;
  fail = false;
  pending: ReturnType<typeof deferred<Response>>[] = [];
  fetch: typeof fetch = (input) => {
    const request = input as Request;
    this.requests.push(request);
    if (this.hold) {
      const response = deferred<Response>();
      this.pending.push(response);
      return response.promise;
    }
    if (this.fail) return Promise.resolve(Response.json({ code: 'internal' }, { status: 500 }));
    const query = new URL(request.url).searchParams;
    const ids = query.get('ids')?.split(',') ?? [],
      handles = query.get('handles')?.split(',') ?? [];
    return Promise.resolve(
      Response.json({
        items: this.people.filter((p) => ids.includes(p.id) || handles.includes(p.handle)),
      }),
    );
  };
}

const disposers: (() => void)[] = [];
afterEach(() => {
  cleanup();
  for (const dispose of disposers.splice(0).reverse()) dispose();
  setDataLayer(undefined);
});

export async function peopleApp({ guest = false, realtime = false, rest = new PeopleRest() } = {}) {
  const bootstrap = guest
    ? {
        ...mockBootstrap,
        role: 'guest' as const,
        user: {
          ...mockBootstrap.user,
          id: '0192f3a0-0000-7000-8000-000000000090',
          display_name: 'Gus Reed',
          handle: '@gus',
        },
      }
    : mockBootstrap;
  const api = createAppApi({ release: 'test', fetch: rest.fetch });
  const queryClient = newQueryClient();
  const context = { bootstrap, api, queryClient, location: createFakeLocation('/') };
  const persisted = await createPersistenceStep({
    store: createMemoryStore(),
    modules: [],
    release: 'test',
  })(context);
  const layer = getDataLayer();
  const socket = createMockRealtimeServer();
  const live = realtime
    ? await createRealtimeStep({ WebSocket: socket.WebSocket, release: 'test' })(context)
    : undefined;
  const services = { ...createDefaultShellServices(), api, user: userFromBootstrap(bootstrap) };
  disposers.push(() => {
    live?.dispose?.();
    persisted?.dispose?.();
    queryClient.clear();
  });
  return {
    api,
    queryClient,
    layer,
    socket,
    rest,
    services,
    async mount(ui: ReactNode): Promise<RenderResult> {
      const root = createRootRoute({ component: () => ui });
      const router = createRouter({
        routeTree: root,
        context: { shell: services, queryClient },
        history: createMemoryHistory({ initialEntries: ['/'] }),
      });
      await router.load();
      return render(
        <QueryClientProvider client={queryClient}>
          <RouterProvider router={router} />
        </QueryClientProvider>,
      );
    },
  };
}
