import {
  createMemoryHistory,
  createRootRoute,
  createRouter,
  RouterProvider,
} from '@tanstack/react-router';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useState } from 'react';
import { createStubApi, type PlatformApi } from '@/data/api';
import { mockBootstrap } from '@/shell/mocks/user';
import type { Role } from '@/shell/sdk';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import type { WorkspaceProject } from './api';
import { ShellServicesContext } from '@/shell/services';
import { ProjectGate } from './ProjectGate';
import { initProjects, resetProjects, setCommittedSlug, type BootstrapProject } from './store';
import type { Bootstrap } from '@wrapt/api-client/platform';

const project = (
  slug: string,
  name: string,
  role: 'admin' | 'member',
  off: readonly string[] = [],
): BootstrapProject => ({
  id: `019a0000-0000-7000-8000-0000000000${slug.length.toString().padStart(2, '0')}`,
  slug,
  name,
  role,
  modules: ['tasks', 'meetings'].map((id) => ({ id, enabled: !off.includes(id) })),
});

function bootstrapOf(projects: BootstrapProject[], isolation = true): Bootstrap {
  return { ...mockBootstrap, isolation, user: { ...mockBootstrap.user, id: 'u-member' }, projects };
}

const workspaceProject = (slug: string, status: 'active' | 'archived'): WorkspaceProject => ({
  id: '019a0000-0000-7000-8000-0000000000aa',
  slug,
  name: 'Orchard',
  description: '',
  currency: 'USD',
  status,
  created_at: '2026-11-01T00:00:00Z',
  updated_at: '2026-11-01T00:00:00Z',
  version: 1,
});

/** A request function that is never expected to matter. */
const idle = () => vi.fn() as unknown as PlatformApi['request'];

function api(
  request: PlatformApi['request'],
  getBootstrap?: () => Promise<Bootstrap>,
): PlatformApi {
  return createStubApi({
    request,
    ...(getBootstrap ? { getBootstrap } : {}),
  });
}

async function open(url: string, platformApi: PlatformApi, role: Role = 'member') {
  const services = createFixtureServices({ role, userId: 'u-member', api: platformApi });
  return renderApp(url, { services });
}

const destination = () => screen.queryByTestId('fixture-destination');

beforeEach(() => {
  localStorage.clear();
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('ProjectGate: no access', () => {
  it('shows the state instead of the module and names nothing inside the project', async () => {
    initProjects(bootstrapOf([project('default', 'Default', 'member')]));
    const request = vi.fn(() =>
      Promise.resolve({ error: {}, response: new Response(null, { status: 404 }) }),
    ) as unknown as PlatformApi['request'];
    const { router } = await open('/fernhill/tasks', api(request));
    expect(
      await screen.findByRole('heading', { name: 'You don’t have access to this project' }),
    ).toBeVisible();
    expect(destination()).toBeNull();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Go to Default' }));
    await waitFor(() => {
      expect(router.state.location.publicHref).toBe('/default');
    });
  });
});

describe('ProjectGate: module is off', () => {
  const off = () => {
    initProjects(bootstrapOf([project('halcyon', 'Halcyon', 'member', ['meetings'])]));
  };

  it('tells a member to ask a project admin and shows no module screen', async () => {
    off();
    await open('/halcyon/meetings', api(idle()));
    expect(
      await screen.findByRole('heading', { name: 'Meetings is off in Halcyon' }),
    ).toBeVisible();
    expect(screen.getByText('Ask a project admin to turn it on.')).toBeVisible();
    expect(screen.queryByRole('button', { name: /Turn on/ })).toBeNull();
    expect(destination()).toBeNull();
  });

  it('lets a project admin turn it on, then shows the module', async () => {
    initProjects(
      bootstrapOf([
        project('halcyon', 'Halcyon', 'admin', ['meetings']),
        project('x', 'X', 'member'),
      ]),
    );
    const request = vi.fn(() =>
      Promise.resolve({ data: {}, response: new Response(null, { status: 200 }) }),
    ) as unknown as PlatformApi['request'];
    const getBootstrap = vi.fn(() =>
      Promise.resolve(
        bootstrapOf([project('halcyon', 'Halcyon', 'admin'), project('x', 'X', 'member')]),
      ),
    );
    await open('/halcyon/meetings', api(request, getBootstrap), 'member');
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Turn on Meetings' }));
    expect(request).toHaveBeenCalledWith(
      'POST',
      '/api/v1/projects/{slug}/modules/{module}:enable',
      expect.objectContaining({ pathParams: { slug: 'halcyon', module: 'meetings' } }),
    );
    await waitFor(() => {
      expect(destination()).not.toBeNull();
    });
    expect(screen.queryByRole('heading', { name: /is off in/ })).toBeNull();
  });

  it('shows the server’s refusal and keeps the state', async () => {
    initProjects(bootstrapOf([project('halcyon', 'Halcyon', 'admin', ['meetings'])]));
    const request = vi.fn(() =>
      Promise.resolve({
        error: { title: 'Project is archived' },
        response: new Response(null, { status: 409 }),
      }),
    ) as unknown as PlatformApi['request'];
    await open('/halcyon/meetings', api(request));
    await userEvent.setup().click(await screen.findByRole('button', { name: 'Turn on Meetings' }));
    expect(await screen.findByRole('alert')).toBeVisible();
    expect(screen.getByRole('heading', { name: 'Meetings is off in Halcyon' })).toBeVisible();
  });

  it('does not gate Home or a module that is on', async () => {
    off();
    await open('/halcyon/tasks', api(idle()));
    await waitFor(() => {
      expect(destination()).not.toBeNull();
    });
  });

  it('does not gate shell pages', async () => {
    off();
    await open('/inbox', api(idle()));
    expect(screen.queryByRole('heading', { name: /is off in/ })).toBeNull();
  });
});

describe('ProjectGate: archived', () => {
  it('shows the banner above a read-only module', async () => {
    initProjects(bootstrapOf([project('default', 'Default', 'member')]));
    const request = vi.fn(() =>
      Promise.resolve({
        data: workspaceProject('orchard', 'archived'),
        response: new Response(null, { status: 200 }),
      }),
    ) as unknown as PlatformApi['request'];
    await open('/orchard/tasks', api(request));
    expect(await screen.findByText(/Orchard is archived and read-only\./)).toBeVisible();
    expect(destination()).not.toBeNull();
    expect(destination()?.closest('[inert]')).not.toBeNull();
  });

  it('uses the threads copy and keeps Threads usable', async () => {
    initProjects(bootstrapOf([project('default', 'Default', 'member')]));
    const request = vi.fn(() =>
      Promise.resolve({
        data: workspaceProject('orchard', 'archived'),
        response: new Response(null, { status: 200 }),
      }),
    ) as unknown as PlatformApi['request'];
    await open('/orchard/threads', api(request));
    expect(await screen.findByText(/Threads already started keep working/)).toBeVisible();
    expect(destination()?.closest('[inert]')).toBeNull();
  });
});

describe('ProjectGate: isolation off', () => {
  it('renders nothing extra', async () => {
    initProjects(bootstrapOf([project('default', 'Default', 'member', ['meetings'])], false));
    await open('/meetings', api(idle()));
    await waitFor(() => {
      expect(destination()).not.toBeNull();
    });
    expect(screen.queryByText(/is archived/)).toBeNull();
    expect(screen.queryByRole('heading', { name: /is off in/ })).toBeNull();
  });
});

describe('ProjectGate: remount on project change', () => {
  /** A screen that records how many times it mounted. */
  let mounts = 0;
  function Screen() {
    useState(() => {
      mounts += 1;
      return null;
    });
    return <p>screen</p>;
  }

  async function mountGate(isolation: boolean) {
    mounts = 0;
    initProjects(
      bootstrapOf(
        [project('default', 'Default', 'member'), project('halcyon', 'Halcyon', 'member')],
        isolation,
      ),
    );
    setCommittedSlug('default');
    const services = createFixtureServices({
      role: 'member',
      userId: 'u-member',
      api: api(idle()),
    });
    const root = createRootRoute({
      component: () => (
        <ProjectGate>
          <Screen />
        </ProjectGate>
      ),
    });
    const router = createRouter({
      routeTree: root,
      history: createMemoryHistory({ initialEntries: ['/'] }),
    });
    render(
      <ShellServicesContext value={services}>
        <RouterProvider router={router} />
      </ShellServicesContext>,
    );
    expect(await screen.findByText('screen')).toBeVisible();
    expect(mounts).toBe(1);
  }

  it('remounts the screen when the project changes while projects are on', async () => {
    await mountGate(true);
    act(() => {
      setCommittedSlug('halcyon');
    });
    await waitFor(() => {
      expect(mounts).toBe(2);
    });
  });

  it('does not remount the screen on a slug change while projects are off', async () => {
    await mountGate(false);
    act(() => {
      setCommittedSlug('halcyon');
    });
    expect(screen.getByText('screen')).toBeVisible();
    expect(mounts).toBe(1);
  });
});
