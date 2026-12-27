import { QueryClient } from '@tanstack/react-query';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { PlatformApi } from '@/data/api';
import { mockBootstrap } from '@/shell/mocks/user';
import { createFixtureServices } from '@/test/fixtures/services';
import { renderApp } from '@/test/render-app';
import type { WorkspaceProject } from './api';
import { commitResolvedLocation, projectGuard, type ProjectGuardArgs } from './guard';
import {
  getProjectsState,
  initProjects,
  lastProjectKey,
  resetProjects,
  setCommittedSlug,
} from './store';

const USER = 'u-member';

function boot(slugs: string[], isolation = true) {
  initProjects({
    ...mockBootstrap,
    isolation,
    user: { ...mockBootstrap.user, id: USER },
    projects: slugs.map((slug, i) => ({
      id: `019a0000-0000-7000-8000-00000000000${String(i + 1)}`,
      slug,
      name: slug,
      role: 'member' as const,
      modules: [],
    })),
  });
}

const workspaceProject = (
  slug: string,
  status: 'active' | 'archived' = 'active',
): WorkspaceProject => ({
  id: '019a0000-0000-7000-8000-0000000000aa',
  slug,
  name: slug,
  description: '',
  currency: 'USD',
  status,
  created_at: '2026-11-01T00:00:00Z',
  updated_at: '2026-11-01T00:00:00Z',
  version: 1,
});

function apiWith(status: number, project?: WorkspaceProject) {
  const request = vi.fn(() =>
    Promise.resolve(
      status === 200
        ? { data: project, response: new Response(null, { status }) }
        : { error: {}, response: new Response(null, { status }) },
    ),
  );
  return { api: { request } as unknown as PlatformApi, request };
}

function args(
  publicHref: string,
  pathname: string,
  api: PlatformApi,
  extra: Partial<ProjectGuardArgs> = {},
  role: 'admin' | 'member' = 'member',
): ProjectGuardArgs {
  return {
    context: {
      queryClient: new QueryClient(),
      shell: createFixtureServices({ api, role }),
    },
    location: { pathname, publicHref, search: { view: 'list' }, hash: 'row-3' },
    ...extra,
  };
}

async function thrown(run: () => Promise<void>): Promise<unknown> {
  try {
    await run();
  } catch (error) {
    return error;
  }
  return undefined;
}

beforeEach(() => {
  localStorage.clear();
  resetProjects();
});
afterEach(() => {
  resetProjects();
});

describe('the project guard: old links', () => {
  it('does nothing while projects are not enabled', async () => {
    boot(['default'], false);
    const { api } = apiWith(200);
    expect(await thrown(() => projectGuard(args('/tasks', '/tasks', api)))).toBeUndefined();
  });

  it('replaces an old link with the same location under the first project', async () => {
    boot(['default', 'halcyon']);
    const { api } = apiWith(200);
    const error = await thrown(() => projectGuard(args('/tasks', '/tasks', api)));
    expect(error).toMatchObject({
      options: { to: '/tasks', search: { view: 'list' }, hash: 'row-3', replace: true },
    });
    // The output rewrite supplies the prefix from the redirect's destination; the current project
    // changes only when the navigation commits.
    expect(getProjectsState().redirectSlug).toBe('default');
    expect(getProjectsState().committedSlug).toBeNull();
  });

  it('prefers the last project when the person can still reach it', async () => {
    boot(['default', 'halcyon']);
    localStorage.setItem(lastProjectKey(USER), 'halcyon');
    const { api } = apiWith(200);
    await thrown(() => projectGuard(args('/crm/companies', '/crm/companies', api)));
    expect(getProjectsState().redirectSlug).toBe('halcyon');
  });

  it('ignores a last project that is archived or gone', async () => {
    boot(['default', 'halcyon']);
    localStorage.setItem(lastProjectKey(USER), 'orchard');
    const { api } = apiWith(200);
    await thrown(() => projectGuard(args('/tasks', '/tasks', api)));
    expect(getProjectsState().redirectSlug).toBe('default');
  });

  it('sends the bare root to the last project too', async () => {
    boot(['default', 'halcyon']);
    const { api } = apiWith(200);
    const error = await thrown(() => projectGuard(args('/', '/', api)));
    expect(error).toMatchObject({ options: { to: '/', replace: true } });
  });

  it('leaves shell paths alone', async () => {
    boot(['default', 'halcyon']);
    const { api } = apiWith(200);
    for (const path of ['/inbox', '/settings/profile', '/admin/projects', '/welcome', '/r/T-1']) {
      expect(await thrown(() => projectGuard(args(path, path, api)))).toBeUndefined();
    }
  });

  it('never loops: a location that carries a project passes', async () => {
    boot(['default', 'halcyon']);
    const { api } = apiWith(200);
    expect(await thrown(() => projectGuard(args('/default/tasks', '/tasks', api)))).toBeUndefined();
  });

  it('does not write the store while preloading', async () => {
    boot(['default', 'halcyon']);
    const { api } = apiWith(200);
    const before = getProjectsState();
    await thrown(() => projectGuard(args('/tasks', '/tasks', api, { preload: true })));
    expect(getProjectsState()).toBe(before);
  });

  it('has nowhere to go for a person without projects: no redirect for an old link', async () => {
    boot([]);
    const { api, request } = apiWith(200);
    expect(await thrown(() => projectGuard(args('/tasks', '/tasks', api)))).toBeUndefined();
    expect(request).not.toHaveBeenCalled();
  });
});

describe('the project guard: slugs', () => {
  it('accepts a slug of the bootstrap without a call', async () => {
    boot(['default', 'halcyon']);
    const { api, request } = apiWith(200);
    expect(await thrown(() => projectGuard(args('/halcyon/tasks', '/tasks', api)))).toBeUndefined();
    expect(request).not.toHaveBeenCalled();
  });

  it('replaces a renamed slug with the canonical one', async () => {
    boot(['default', 'halcyon']);
    const { api, request } = apiWith(200, workspaceProject('halcyon'));
    const error = await thrown(() => projectGuard(args('/hlcyn/tasks', '/tasks', api)));
    expect(request).toHaveBeenCalledWith(
      'GET',
      '/api/v1/projects/{slug}',
      expect.objectContaining({ pathParams: { slug: 'hlcyn' } }),
    );
    expect(error).toMatchObject({ options: { to: '/tasks', replace: true } });
    expect(getProjectsState().redirectSlug).toBe('halcyon');
    expect(getProjectsState().committedSlug).toBeNull();
  });

  it('shows an archived project, which is not in the bootstrap, read-only', async () => {
    boot(['default']);
    const { api } = apiWith(200, workspaceProject('orchard', 'archived'));
    expect(await thrown(() => projectGuard(args('/orchard/tasks', '/tasks', api)))).toBeUndefined();
    expect(getProjectsState().resolutions.orchard).toMatchObject({ kind: 'archived' });
  });

  it('keeps the currency of an archived project it resolved', async () => {
    boot(['default']);
    const { api } = apiWith(200, { ...workspaceProject('orchard', 'archived'), currency: 'EUR' });
    await thrown(() => projectGuard(args('/orchard/tasks', '/tasks', api)));
    const resolution = getProjectsState().resolutions.orchard;
    expect(resolution?.kind === 'archived' && resolution.access.currency).toBe('EUR');
  });

  it.each([403, 404])('answers %i with the no-access state', async (status) => {
    boot(['default']);
    const { api } = apiWith(status);
    expect(
      await thrown(() => projectGuard(args('/fernhill/tasks', '/tasks', api))),
    ).toBeUndefined();
    expect(getProjectsState().resolutions.fernhill).toEqual({ kind: 'no_access' });
  });

  it('answers the no-access state for a person without any project (M5)', async () => {
    boot([]);
    const { api, request } = apiWith(403);
    expect(
      await thrown(() => projectGuard(args('/fernhill/tasks', '/tasks', api))),
    ).toBeUndefined();
    expect(request).toHaveBeenCalled();
    expect(getProjectsState().resolutions.fernhill).toEqual({ kind: 'no_access' });
  });

  it('keeps the identity, role and module states of an archived project (M2)', async () => {
    boot(['default']);
    const request = vi.fn((_method: string, path: string) =>
      Promise.resolve(
        path === '/api/v1/projects/{slug}/modules'
          ? {
              data: {
                items: [{ module: 'meetings', enabled: false }],
              },
              response: new Response(null, { status: 200 }),
            }
          : {
              data: workspaceProject('orchard', 'archived'),
              response: new Response(null, { status: 200 }),
            },
      ),
    );
    const api = { request } as unknown as PlatformApi;
    // A workspace admin is `admin` in a project they are not listed in (ADR-0112).
    await thrown(() => projectGuard(args('/orchard/tasks', '/tasks', api, {}, 'admin')));
    expect(getProjectsState().resolutions.orchard).toMatchObject({
      kind: 'archived',
      access: {
        slug: 'orchard',
        name: 'orchard',
        role: 'admin',
        modules: [{ id: 'meetings', enabled: false }],
      },
    });
  });

  it('reads a member as a member in the project it resolved (M2)', async () => {
    boot(['default']);
    const request = vi.fn(() =>
      Promise.resolve({
        data: workspaceProject('orchard', 'archived'),
        response: new Response(null, { status: 200 }),
      }),
    );
    const api = { request } as unknown as PlatformApi;
    await thrown(() => projectGuard(args('/orchard/tasks', '/tasks', api)));
    expect(getProjectsState().resolutions.orchard).toMatchObject({
      kind: 'archived',
      access: { slug: 'orchard', role: 'member' },
    });
  });

  it('lets another failure reach the route error view', async () => {
    boot(['default']);
    const { api } = apiWith(500);
    expect(await thrown(() => projectGuard(args('/fernhill/tasks', '/tasks', api)))).toBeDefined();
  });
});

describe('the project guard: cancelled navigations (M1)', () => {
  it('does not change the current project when a slow lookup resolves after an abort', async () => {
    boot(['default', 'halcyon']);
    setCommittedSlug('default');
    let release: (value: unknown) => void = () => undefined;
    const request = vi.fn(
      () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    );
    const api = { request } as unknown as PlatformApi;
    const controller = new AbortController();
    const run = thrown(() =>
      projectGuard(args('/hlcyn/tasks', '/tasks', api, { abortController: controller })),
    );
    expect(request).toHaveBeenCalledWith(
      'GET',
      '/api/v1/projects/{slug}',
      expect.objectContaining({ signal: controller.signal }),
    );
    // Another navigation committed meanwhile; this one is cancelled.
    setCommittedSlug('default');
    controller.abort();
    release({ data: workspaceProject('halcyon'), response: new Response(null, { status: 200 }) });
    expect(await run).toBeUndefined();
    expect(getProjectsState().committedSlug).toBe('default');
    expect(getProjectsState().redirectSlug).toBeNull();
    expect(getProjectsState().resolutions).toEqual({});
  });
});

describe('the committed location (M4)', () => {
  const segments = new Set(['tasks', 'crm']);

  it('starts a shell page in the validated last project', () => {
    boot(['default', 'halcyon']);
    localStorage.setItem(lastProjectKey(USER), 'halcyon');
    commitResolvedLocation('/inbox', segments);
    expect(getProjectsState().committedSlug).toBe('halcyon');
    // A shell page is not a visit to the project.
    expect(localStorage.getItem(lastProjectKey(USER))).toBe('halcyon');
  });

  it('falls back to the first project when the last one is gone', () => {
    boot(['default', 'halcyon']);
    localStorage.setItem(lastProjectKey(USER), 'orchard');
    commitResolvedLocation('/admin/projects', segments);
    expect(getProjectsState().committedSlug).toBe('default');
  });

  it('keeps the project the person was in on a shell page', () => {
    boot(['default', 'halcyon']);
    localStorage.setItem(lastProjectKey(USER), 'halcyon');
    commitResolvedLocation('/default/tasks', segments);
    commitResolvedLocation('/inbox', segments);
    expect(getProjectsState().committedSlug).toBe('default');
  });

  it('commits a carried redirect destination and clears it', () => {
    boot(['default', 'halcyon']);
    commitResolvedLocation('/halcyon/tasks', segments);
    expect(getProjectsState().committedSlug).toBe('halcyon');
    expect(getProjectsState().redirectSlug).toBeNull();
  });
});

describe('the project guard in the router', () => {
  it('turns an old link into the last project URL', async () => {
    boot(['default', 'halcyon']);
    const { router } = await renderApp('/tasks', { services: createFixtureServices() });
    expect(router.state.location.publicHref).toBe('/default/tasks');
    expect(router.state.location.pathname).toBe('/tasks');
    expect(router.history.length).toBe(1);
  });

  it("keeps today's URLs with isolation off", async () => {
    boot(['default'], false);
    const { router } = await renderApp('/tasks', { services: createFixtureServices() });
    expect(router.state.location.publicHref).toBe('/tasks');
  });

  it('opens a project URL and records the committed slug', async () => {
    boot(['default', 'halcyon']);
    const { router } = await renderApp('/halcyon/tasks', { services: createFixtureServices() });
    expect(router.state.location.pathname).toBe('/tasks');
    expect(router.state.location.publicHref).toBe('/halcyon/tasks');
    expect(getProjectsState().committedSlug).toBe('halcyon');
    expect(localStorage.getItem(lastProjectKey(USER))).toBe('halcyon');
  });

  it("preloading another project's link does not change the current project", async () => {
    boot(['default', 'halcyon']);
    const { router } = await renderApp('/default/tasks', { services: createFixtureServices() });
    await router.preloadRoute({ to: '/crm' } as never);
    expect(getProjectsState().committedSlug).toBe('default');
  });

  it('keeps the committed slug of a project on navigation inside it', async () => {
    boot(['default', 'halcyon']);
    const { router } = await renderApp('/halcyon/tasks', { services: createFixtureServices() });
    await router.navigate({ to: '/crm' } as never);
    expect(router.state.location.publicHref).toBe('/halcyon/crm');
  });
});
