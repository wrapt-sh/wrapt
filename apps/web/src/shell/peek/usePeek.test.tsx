import { QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterContextProvider, RouterProvider } from '@tanstack/react-router';
import { act, render, renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it } from 'vitest';
import { createQueryClient } from '@/query-client';
import { createAppRouter } from '@/router';
import { createFixtureServices } from '@/test/fixtures/services';
import { createTestRouteTree } from '@/test/route-tree';
import { usePeekInvokerStore } from './invoker-store';
import { usePeek } from './usePeek';

async function setup(url: string, entries?: string[]) {
  const services = createFixtureServices({ role: 'admin' });
  const queryClient = createQueryClient();
  const router = createAppRouter({
    queryClient,
    shell: services,
    history: createMemoryHistory({ initialEntries: entries ?? [url] }),
    routeTree: createTestRouteTree(services.registry.modules),
  });
  await router.load();
  // The provider keeps the router subscribed to its history (a Back must reach the router).
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await waitFor(() => {
    if (router.state.status !== 'idle') throw new Error('router busy');
  });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <RouterContextProvider router={router}>{children}</RouterContextProvider>
  );
  const hook = renderHook(() => usePeek(), { wrapper });
  return { router, hook };
}

const search = (router: Awaited<ReturnType<typeof setup>>['router']) =>
  router.state.location.search as { peek?: string };
const pushed = (router: Awaited<ReturnType<typeof setup>>['router']) =>
  router.state.location.state.peekPushed;

beforeEach(() => {
  usePeekInvokerStore.getState().clear();
});

describe('usePeek', () => {
  it('reports no ref when the URL has no peek', async () => {
    const { hook } = await setup('/tasks');
    expect(hook.result.current.ref).toBeUndefined();
  });

  it('opens with a push: one new entry, peek in the URL, peekPushed in the history state', async () => {
    const { router, hook } = await setup('/tasks');
    expect(router.history.length).toBe(1);
    await act(async () => {
      await hook.result.current.open('T-205');
    });
    expect(router.state.location.pathname).toBe('/tasks');
    expect(search(router).peek).toBe('T-205');
    expect(pushed(router)).toBe(true);
    expect(router.history.length).toBe(2);
    expect(hook.result.current.ref).toBe('T-205');
  });

  it('keeps the other search params and the hash when it opens', async () => {
    const { router, hook } = await setup('/inbox/review?item=PC-88#top');
    await act(async () => {
      await hook.result.current.open('T-205');
    });
    expect(router.state.location.pathname).toBe('/inbox/review');
    expect(router.state.location.search).toMatchObject({ item: 'PC-88', peek: 'T-205' });
    expect(router.state.location.hash).toBe('top');
  });

  it('replaces while a peek is open, keeping peekPushed and the first invoker', async () => {
    const first = document.createElement('button');
    const second = document.createElement('button');
    document.body.append(first, second);
    const { router, hook } = await setup('/tasks');
    await act(async () => {
      await hook.result.current.open('T-205', { invoker: first });
    });
    await act(async () => {
      await hook.result.current.open('N-4', { invoker: second });
    });
    expect(search(router).peek).toBe('N-4');
    expect(pushed(router)).toBe(true);
    expect(router.history.length).toBe(2);
    expect(usePeekInvokerStore.getState().invoker).toBe(first);
    first.remove();
    second.remove();
  });

  it('records the focused element as the invoker when none is passed', async () => {
    const button = document.createElement('button');
    document.body.append(button);
    button.focus();
    const { hook } = await setup('/tasks');
    await act(async () => {
      await hook.result.current.open('T-205');
    });
    expect(usePeekInvokerStore.getState().invoker).toBe(button);
    button.remove();
  });

  it('closes a pushed peek with history.back()', async () => {
    const { router, hook } = await setup('/tasks');
    await act(async () => {
      await hook.result.current.open('T-205');
    });
    act(() => {
      hook.result.current.close();
    });
    await waitFor(() => {
      expect(search(router).peek).toBeUndefined();
    });
    expect(router.state.location.pathname).toBe('/tasks');
    // Back moved the index; no entry was added.
    expect(router.history.location.state.__TSR_index).toBe(0);
    expect(router.history.length).toBe(2);
  });

  it('closes a deep-linked peek by replacing the URL without peek', async () => {
    const { router, hook } = await setup('/tasks?peek=T-205');
    expect(hook.result.current.ref).toBe('T-205');
    expect(router.history.length).toBe(1);
    act(() => {
      hook.result.current.close();
    });
    await waitFor(() => {
      expect(search(router).peek).toBeUndefined();
    });
    expect(router.state.location.pathname).toBe('/tasks');
    expect(router.history.length).toBe(1);
    expect(router.history.location.state.__TSR_index).toBe(0);
  });

  it('keeps a deep-linked peek unpushed when navigating inside it', async () => {
    const { router, hook } = await setup('/tasks?peek=T-205');
    await act(async () => {
      await hook.result.current.open('N-4');
    });
    expect(search(router).peek).toBe('N-4');
    expect(pushed(router)).toBeFalsy();
    expect(router.history.length).toBe(1);
  });

  it('does nothing when closed with no peek open', async () => {
    const { router, hook } = await setup('/tasks', ['/inbox', '/tasks']);
    act(() => {
      hook.result.current.close();
    });
    expect(router.state.location.pathname).toBe('/tasks');
  });
});
