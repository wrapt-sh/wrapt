import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { act, render, screen, waitFor } from '@testing-library/react';
import { useSyncExternalStore } from 'react';
import { describe, expect, it, vi } from 'vitest';
import type { LoopListState } from '../hooks/useLoopList';
import type { LoopGroup } from '../list-model';
import { loopSearchSchema, type LoopSearch } from '../search-params';
import type { LoopListItem } from '../types';
import { LoopsHome } from './LoopsHome';

vi.mock('../hooks/useLoopList', () => ({ useLoopList: () => useFakeLoopList() }));

const listeners = new Set<() => void>();
let current: LoopListState;

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

/** The list as React Query delivers it: a synchronous external-store update. */
function useFakeLoopList(): LoopListState {
  return useSyncExternalStore(subscribe, () => current);
}

function answer(next: LoopListState) {
  current = next;
  listeners.forEach((listener) => {
    listener();
  });
}

const PENDING: LoopListState = {
  status: 'pending',
  items: [],
  groups: [],
  total: undefined,
  refetch: () => undefined,
};

function loaded(key: string): LoopListState {
  const item = { key, status: 'active', pending_reviews: 0 } as unknown as LoopListItem;
  const group: LoopGroup = { id: 'active', label: 'Active', items: [item] };
  return {
    status: 'success',
    items: [item],
    groups: [group],
    total: undefined,
    refetch: () => undefined,
  };
}

/** `/loops` (LoopsHome over a list the test answers), a loop page and another page. */
async function landing(url = '/loops') {
  answer(PENDING);
  const root = createRootRoute();
  const home = createRoute({
    getParentRoute: () => root,
    path: '/loops/',
    validateSearch: loopSearchSchema,
    component: function Home() {
      // Annotated: the route refers to itself here, which TypeScript cannot infer.
      const search: LoopSearch = home.useSearch();
      return (
        <>
          {search.new === 1 && <p>New loop dialog</p>}
          <LoopsHome search={search} />
        </>
      );
    },
  });
  const loop = createRoute({
    getParentRoute: () => root,
    path: '/loops/$key',
    component: function Page() {
      return <p>Loop {loop.useParams().key}</p>;
    },
  });
  const tasks = createRoute({
    getParentRoute: () => root,
    path: '/tasks',
    component: function Page() {
      return <p>Tasks</p>;
    },
  });
  const router = createRouter({
    routeTree: root.addChildren([home, loop, tasks]),
    history: createMemoryHistory({ initialEntries: [url] }),
  });
  await router.load();
  render(<RouterProvider router={router} />);
  await screen.findByRole('status', { name: 'Loading loops' });
  return router;
}

describe('LoopsHome, the /loops landing', () => {
  it('hands over to the first loop once the list arrives', async () => {
    const router = await landing();
    act(() => {
      answer(loaded('L-1'));
    });
    expect(await screen.findByText('Loop L-1')).toBeVisible();
    expect(router.state.location.pathname).toBe('/loops/L-1');
  });

  // Browser journey "@LOOP-FR-01 creates a custom VM loop" failed on slow runners (main,
  // 2026-10-29): a navigation moves the router's location at once but renders in a transition,
  // so a list that arrived in between handed over from the stale landing and replaced ?new=1.
  it('keeps a New loop click made while the list loads', async () => {
    const router = await landing();
    act(() => {
      void router.navigate({
        to: '.',
        search: (prev: Record<string, unknown>) => ({ ...prev, new: 1 }),
      } as never);
      answer(loaded('L-1'));
    });
    expect(await screen.findByText('New loop dialog')).toBeVisible();
    await waitFor(() => {
      expect(router.state.status).toBe('idle');
    });
    expect(router.state.location.pathname).toMatch(/^\/loops\/?$/);
    expect(screen.queryByText('Loop L-1')).toBeNull();
  });

  it('leaves a page opened elsewhere while the list loads alone', async () => {
    const router = await landing();
    act(() => {
      void router.navigate({ to: '/tasks' } as never);
      answer(loaded('L-1'));
    });
    expect(await screen.findByText('Tasks')).toBeVisible();
    await waitFor(() => {
      expect(router.state.status).toBe('idle');
    });
    expect(router.state.location.pathname).toBe('/tasks');
  });

  it('waits behind the open dialog and hands over once it closes', async () => {
    const router = await landing('/loops?new=1');
    act(() => {
      answer(loaded('L-1'));
    });
    await waitFor(() => {
      expect(router.state.status).toBe('idle');
    });
    expect(screen.getByText('New loop dialog')).toBeVisible();
    expect(router.state.location.pathname).toMatch(/^\/loops\/?$/);
    act(() => {
      void router.navigate({ to: '.', search: {}, replace: true } as never);
    });
    expect(await screen.findByText('Loop L-1')).toBeVisible();
    expect(router.state.location.pathname).toBe('/loops/L-1');
  });
});
