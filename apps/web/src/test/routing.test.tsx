import { screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { moduleMounts } from '@/routes/module-mounts.gen';
import { registry } from '@/shell/modules';
import { runAxe } from './axe';
import { renderApp } from './render-app';

describe('app routing', () => {
  it('renders the frame and the Home placeholder at /', async () => {
    await renderApp('/');
    expect(within(screen.getByRole('banner')).getByText('Wrapt')).toBeInTheDocument();
    expect(await screen.findByRole('heading', { name: 'Home' })).toBeInTheDocument();
  });

  it('lists registry modules in the frame and navigates to Tasks', async () => {
    await renderApp('/');
    const nav = screen.getByRole('navigation', { name: 'Modules' });
    const link = within(nav).getByRole('link', { name: 'Tasks' });
    expect(link).toHaveAttribute('href', '/tasks');
    await userEvent.click(link);
    expect(await screen.findByRole('heading', { name: 'Tasks' })).toBeInTheDocument();
    expect(screen.getByRole('banner')).toBeInTheDocument();
  });

  it('wires validateSearch on /tasks', async () => {
    const { router } = await renderApp('/tasks?view=list');
    expect(router.state.location.search).toEqual({ view: 'list' });
    expect(await screen.findByRole('heading', { name: 'Tasks', level: 1 })).toBeInTheDocument();
  });

  it('drops an invalid view without throwing', async () => {
    const { router } = await renderApp('/tasks?view=bogus');
    expect(router.state.location.search).toEqual({});
    expect(await screen.findByRole('heading', { name: 'Tasks', level: 1 })).toBeInTheDocument();
  });

  it('keeps owner=me on /tasks (for the My tasks shortcut) and drops other owners', async () => {
    const { router } = await renderApp('/tasks?owner=me');
    expect(router.state.location.search).toEqual({ owner: 'me' });
    const second = await renderApp('/tasks?owner=nobody');
    expect(second.router.state.location.search).toEqual({});
  });

  it('shows the not-found view inside the frame', async () => {
    await renderApp('/does-not-exist');
    expect(await screen.findByRole('heading', { name: 'Page not found' })).toBeInTheDocument();
    expect(screen.getByRole('banner')).toBeInTheDocument();
  });

  it('sets the router preload defaults', async () => {
    const { router } = await renderApp('/');
    expect(router.options.defaultPreload).toBe('intent');
    expect(router.options.defaultPreloadStaleTime).toBe(0);
  });

  it('mounts exactly the modules of the registry', () => {
    const mounted = moduleMounts.map((mount) => mount.pathPrefix).sort();
    const registered = registry.modules.map((m) => m.basePath).sort();
    expect(mounted).toEqual(registered);
  });

  it('has a route for every registry module in the router', async () => {
    const { router } = await renderApp('/');
    for (const { basePath } of registry.modules) {
      expect(Object.keys(router.routesByPath)).toContain(basePath);
    }
  });

  it.each(['/', '/tasks'])(
    'has no critical or serious accessibility violations at %s',
    async (url) => {
      const { container } = await renderApp(url);
      // The view's h1; Home also has panel headings.
      await screen.findByRole('heading', { level: 1 });
      expect(await runAxe(container)).toEqual([]);
    },
  );
});
