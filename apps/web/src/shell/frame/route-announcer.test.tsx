import { screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { QueryClientProvider } from '@tanstack/react-query';
import { createMemoryHistory, RouterProvider } from '@tanstack/react-router';
import { render } from '@testing-library/react';
import { act } from 'react';
import { describe, expect, it } from 'vitest';
import { NAV, type NavConfig } from '@/shell/nav.config';
import { createFixtureServices } from '@/test/fixtures/services';
import { createQueryClient } from '@/query-client';
import { createAppRouter } from '@/router';
import { createTestRouteTree } from '@/test/route-tree';
import { renderApp } from '@/test/render-app';

/** Loops placed as a tab of Threads by an override: the generic tab mechanics (ADR-0026). */
const AS_TAB: NavConfig = {
  ...NAV,
  overrides: { ...NAV.overrides, loops: { placement: 'tab', parent: 'threads', order: 20 } },
};

const admin = () => createFixtureServices({ role: 'admin' });
const adminTab = () => createFixtureServices({ role: 'admin', nav: AS_TAB });
const h1 = () => screen.getByRole('heading', { level: 1 });
const liveRegion = () =>
  screen
    .getAllByRole('status')
    .filter((el) => el.getAttribute('aria-atomic') === 'true')[0] as HTMLElement;

describe('route announcer: focus', () => {
  it('does not move focus on the first load', async () => {
    await renderApp('/tasks');
    expect(document.activeElement).toBe(document.body);
  });

  it('does not move focus on the first load of a deep link to /r/<ref>, which redirects', async () => {
    const { router } = await renderApp('/r/T-205', { services: admin() });
    expect(router.state.location.pathname).toBe('/tasks/T-205');
    expect(document.activeElement).toBe(document.body);
    expect(liveRegion()).toBeEmptyDOMElement();
  });

  it('does not move focus when the app mounts before the first load settles (as main.tsx does)', async () => {
    const shell = admin();
    const queryClient = createQueryClient();
    const router = createAppRouter({
      queryClient,
      shell,
      history: createMemoryHistory({ initialEntries: ['/r/T-205'] }),
      routeTree: createTestRouteTree(shell.registry.modules),
    });
    // No router.load() first: the provider starts the load, and the redirect settles after mount.
    render(
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>,
    );
    await screen.findByRole('heading', { level: 1, name: 'Tasks' });
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-205');
    });
    expect(document.activeElement).toBe(document.body);
    expect(liveRegion()).toBeEmptyDOMElement();
  });

  it('moves focus to the view h1 on a pathname change and announces title and tab', async () => {
    const { router } = await renderApp('/', { services: adminTab() });
    await act(() => router.navigate({ to: '/loops/L-3' } as never));
    await waitFor(() => {
      expect(h1()).toHaveFocus();
    });
    expect(h1()).toHaveTextContent('Threads');
    await waitFor(() => {
      expect(liveRegion()).toHaveTextContent('Threads, Loops');
    });
  });

  it('announces just the title where there is no tab', async () => {
    const { router } = await renderApp('/', { services: admin() });
    await act(() => router.navigate({ to: '/settings' }));
    await waitFor(() => {
      expect(liveRegion()).toHaveTextContent(/^Settings$/);
    });
    expect(h1()).toHaveFocus();
  });

  it('does not move focus on a search-param change', async () => {
    const { router } = await renderApp('/tasks');
    const link = screen.getByRole('link', { name: 'Wrapt' });
    link.focus();
    await act(() => router.navigate({ to: '/tasks', search: { view: 'list' } }));
    expect(router.state.location.search).toEqual({ view: 'list' });
    expect(await screen.findByRole('heading', { name: 'Tasks', level: 1 })).toBeInTheDocument();
    expect(link).toHaveFocus();
    expect(liveRegion()).toBeEmptyDOMElement();
  });

  it('moves focus on an in-app navigation to /r/<ref> and its redirect', async () => {
    const { router } = await renderApp('/', { services: admin() });
    await act(() => router.navigate({ to: '/r/$', params: { _splat: 'T-205' } }));
    await waitFor(() => {
      expect(router.state.location.pathname).toBe('/tasks/T-205');
    });
    await waitFor(() => {
      expect(h1()).toHaveFocus();
    });
    expect(h1()).toHaveTextContent('Tasks');
  });

  it('leaves focus in an open dialog, which traps it, and still announces', async () => {
    const { router } = await renderApp('/', { services: admin() });
    // A dialog that opened with the navigation (a `?new=1` link handed over to another path).
    const dialog = document.createElement('div');
    dialog.setAttribute('role', 'dialog');
    const field = document.createElement('input');
    dialog.append(field);
    document.body.append(dialog);
    field.focus();
    try {
      await act(() => router.navigate({ to: '/settings' }));
      await waitFor(() => {
        expect(liveRegion()).toHaveTextContent(/^Settings$/);
      });
      expect(field).toHaveFocus();
    } finally {
      dialog.remove();
    }
  });

  it('moves focus after a click on a module link', async () => {
    await renderApp('/', { services: admin() });
    await userEvent.click(screen.getByRole('link', { name: 'Meetings' }));
    await waitFor(() => {
      expect(h1()).toHaveFocus();
    });
  });
});

describe('document title', () => {
  it.each([
    ['/', 'Home · Wrapt'],
    ['/tasks', 'Tasks · Wrapt'],
    ['/inbox', 'Inbox · Wrapt'],
    ['/does-not-exist', 'Not found · Wrapt'],
  ])('%s is "%s"', async (url, title) => {
    await renderApp(url);
    await waitFor(() => {
      expect(document.title).toBe(title);
    });
  });

  it('follows the model on module routes', async () => {
    await renderApp('/loops/L-3', { services: adminTab() });
    await waitFor(() => {
      expect(document.title).toBe('Threads · Wrapt');
    });
  });
});

describe('skip link', () => {
  it('is the first tab stop and moves focus to <main id="main">', async () => {
    const user = userEvent.setup();
    await renderApp('/tasks');
    await user.tab();
    const skip = screen.getByRole('link', { name: 'Skip to content' });
    expect(skip).toHaveFocus();
    expect(skip).toHaveAttribute('href', '#main');
    await user.keyboard('{Enter}');
    const main = screen.getByRole('main');
    expect(main).toHaveAttribute('id', 'main');
    expect(main).toHaveFocus();
  });

  it('does not add a history entry', async () => {
    const user = userEvent.setup();
    const { router } = await renderApp('/tasks');
    const before = router.history.length;
    await user.click(screen.getByRole('link', { name: 'Skip to content' }));
    expect(router.history.length).toBe(before);
    expect(router.state.location.hash).toBe('');
  });
});
