import { screen } from '@testing-library/react';
import { describe, expect, it } from 'vitest';
import { routeTree } from '@/routeTree.gen';
import { fixtureModules } from './fixtures/modules';
import { createFixtureServices } from './fixtures/services';
import { renderApp } from './render-app';
import { createTestRouteTree } from './route-tree';

const dest = () => ({
  route: screen.getByTestId('fixture-route').textContent,
  params: JSON.parse(screen.getByTestId('fixture-params').textContent) as unknown,
  search: JSON.parse(screen.getByTestId('fixture-search').textContent) as unknown,
  hash: screen.getByTestId('fixture-hash').textContent,
});

describe('createTestRouteTree (plan 4.10)', () => {
  it('mounts fixture module routes that render route id, params, search and hash', async () => {
    await renderApp('/tasks/T-205', { services: createFixtureServices() });
    expect(await screen.findByTestId('fixture-destination')).toBeInTheDocument();
    expect(dest()).toEqual({
      route: '/tasks/$ref',
      params: { ref: 'T-205' },
      search: {},
      hash: '',
    });
  });

  it('has a route for the index, tabs and every ref target of every fixture module', async () => {
    const { router } = await renderApp('/', { services: createFixtureServices() });
    const paths = Object.keys(router.routesByPath);
    for (const expected of [
      '/tasks',
      '/meetings/actions',
      '/loops/$ref/runs/$run',
      '/ab/flags/$ref',
      '/crm/deals/$ref',
      '/product/metrics/$ref',
      '/crm/people/$ref',
    ]) {
      expect(paths).toContain(expected);
    }
    // One route per module base path.
    for (const m of fixtureModules) expect(paths).toContain(m.basePath);
  });

  it('keeps `t` on /meetings/$ref', async () => {
    await renderApp('/meetings/M-41?t=754', { services: createFixtureServices() });
    expect((await screen.findByTestId('fixture-destination')).isConnected).toBe(true);
    expect(dest().search).toEqual({ t: 754 });
  });

  it('validates `t` on /meetings/$ref: a bad value is dropped', async () => {
    await renderApp('/meetings/M-41?t=abc', { services: createFixtureServices() });
    expect((await screen.findByTestId('fixture-destination')).isConnected).toBe(true);
    expect(dest().search).toEqual({});
  });

  it('mounts the same shell routes and root options as the generated tree', async () => {
    const { router } = await renderApp('/', { services: createFixtureServices() });
    for (const path of [
      '/',
      '/inbox',
      '/inbox/$tab',
      '/search',
      '/welcome',
      '/r/$',
      '/plugins/$id/panels/$panel',
      '/settings',
      '/admin',
    ]) {
      expect(Object.keys(router.routesByPath)).toContain(path);
    }
    const real = await renderApp('/', { routeTree: 'real' });
    for (const path of Object.keys(real.router.routesByPath)) {
      // Module routes are the module's own; the test tree draws fixtures for them.
      if (
        path === '/tasks' ||
        path.startsWith('/tasks/') ||
        path.startsWith('/notes/') ||
        path === '/boards' ||
        path.startsWith('/boards/') ||
        path === '/threads' ||
        path.startsWith('/threads/') ||
        path === '/loops/' ||
        path.startsWith('/loops/') ||
        path === '/meetings' ||
        path.startsWith('/meetings/') ||
        path === '/campaigns' ||
        path.startsWith('/campaigns/') ||
        path === '/crm/' ||
        path.startsWith('/crm/') ||
        path === '/product' ||
        path.startsWith('/product/') ||
        path.startsWith('/revenue/') ||
        path === '/ab' ||
        path.startsWith('/ab/')
      )
        continue;
      expect(Object.keys(router.routesByPath)).toContain(path);
    }
  });

  it('applies the root peek validation in the test tree too', async () => {
    const { router } = await renderApp('/tasks/T-1?peek=t-205', {
      services: createFixtureServices(),
    });
    expect(router.state.location.search).toMatchObject({ peek: 'T-205' });
  });

  it('never mutates the generated tree', () => {
    const before = JSON.stringify(Object.keys(routeTree.children ?? {}).sort());
    const childCount = Object.keys(routeTree.children ?? {}).length;
    createTestRouteTree(fixtureModules);
    createTestRouteTree(fixtureModules);
    expect(JSON.stringify(Object.keys(routeTree.children ?? {}).sort())).toBe(before);
    expect(Object.keys(routeTree.children ?? {}).length).toBe(childCount);
  });
});
