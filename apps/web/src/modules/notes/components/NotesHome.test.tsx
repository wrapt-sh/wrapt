import { QueryClient, QueryClientProvider, useQuery } from '@tanstack/react-query';
import {
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { act, render, screen, waitFor } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import type { NoteList } from '../types';
import { NotesHome } from './NotesHome';

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

const list = (key: string) => ({ items: [{ key }] }) as unknown as NoteList;

/**
 * `/notes` (NotesHome over a recent list the test answers) and `/notes/$key`, whose loader waits
 * for `page`, so a navigation stays pending as a code-split page does on a slow dev server.
 */
async function landing() {
  const recent = deferred<NoteList>();
  const page = deferred<undefined>();
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const root = createRootRoute();
  const index = createRoute({
    getParentRoute: () => root,
    path: '/notes/',
    component: function Landing() {
      const query = useQuery({ queryKey: ['recent'], queryFn: () => recent.promise });
      return <NotesHome recent={query} />;
    },
  });
  const notePage = createRoute({
    getParentRoute: () => root,
    path: '/notes/$key',
    loader: () => page.promise,
    component: function Page() {
      return <p>Page {notePage.useParams().key}</p>;
    },
  });
  const router = createRouter({
    routeTree: root.addChildren([index, notePage]),
    history: createMemoryHistory({ initialEntries: ['/notes'] }),
  });
  await router.load();
  render(
    <QueryClientProvider client={queryClient}>
      <RouterProvider router={router} />
    </QueryClientProvider>,
  );
  await screen.findByText('Loading pages…');
  return { router, recent, page };
}

describe('NotesHome, the /notes landing', () => {
  it('hands over to the most recent page', async () => {
    const { router, recent, page } = await landing();
    await act(async () => {
      recent.resolve(list('N-3'));
      page.resolve(undefined);
      await recent.promise;
    });
    expect(await screen.findByText('Page N-3')).toBeVisible();
    expect(router.state.location.pathname).toBe('/notes/N-3');
  });

  // As in e2e notes.spec.ts: the tree's "+" (or any page link) used while the
  // landing was still mounted lost to the landing's handover when the recent list arrived.
  it('leaves a page the user opened before the recent list arrived alone', async () => {
    const { router, recent, page } = await landing();
    // Maya creates a page from the tree: the app navigates to it; the page is still loading.
    act(() => {
      void router.navigate({ to: '/notes/$key', params: { key: 'N-14' } });
    });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/notes/N-14');
    });
    // The recent list arrives while the landing is still on screen, then the page finishes.
    await act(async () => {
      recent.resolve(list('N-3'));
      await recent.promise;
    });
    await waitFor(() => {
      expect(screen.queryByText('Loading pages…')).toBeNull();
    });
    await act(async () => {
      page.resolve(undefined);
      await page.promise;
    });
    await waitFor(() => {
      expect(router.state.status).toBe('idle');
    });
    expect(router.state.location.pathname).toBe('/notes/N-14');
    expect(await screen.findByText('Page N-14')).toBeVisible();
  });
});
