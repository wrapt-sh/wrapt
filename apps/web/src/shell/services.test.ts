import type { Bootstrap } from '@wrapt/api-client/platform';
import { describe, expect, it, vi } from 'vitest';
import { createStubApi } from '@/data/api';
import { fixtureModules } from '@/test/fixtures/modules';
import { mockBootstrap } from './mocks/user';
import { registry } from './modules';
import { NAV } from './nav.config';
import { RECENT_KEY } from './prefs';
import { createDefaultShellServices, createShellServices, enabledManifests } from './services';
import resolverSource from './mocks/resolver.ts?raw';
import searchSource from './mocks/search.ts?raw';
import userSource from './mocks/user.ts?raw';
import servicesSource from './services.ts?raw';

describe('createDefaultShellServices', () => {
  const services = createDefaultShellServices();

  it('builds the registry from src/modules', () => {
    expect(services.registry).toBe(registry);
    expect(services.registry.modules.map((m) => m.id)).toEqual([
      'tasks',
      'notes',
      'boards',
      'threads',
      'loops',
      'meetings',
      'web',
      'product',
      'revenue',
      'ab',
      'crm',
      'campaigns',
    ]);
  });

  it('carries the nav overrides, the mock user and the platform', () => {
    expect(services.nav).toBe(NAV);
    expect(services.user).toMatchObject({ name: 'Maya Lind', handle: '@maya', role: 'admin' });
    expect(['mac', 'other']).toContain(services.platform);
    // The mock bootstrap's client-visible gates (Tasks' kill switch is on by default).
    expect(services.features).toEqual([
      'tasks.enabled',
      'notes.enabled',
      'boards.enabled',
      'threads.enabled',
      'loops.enabled',
      'meetings.enabled',
      'crm.enabled',
      'web.enabled',
      'product.enabled',
      'ab.enabled',
      'campaigns.enabled',
    ]);
  });

  it('resolves refs for the mock admin and searches the fixtures', async () => {
    expect((await services.refs.resolve('T-205')).state).toBe('active');
    expect((await services.refs.resolve('C-41')).state).toBe('active');
    const { groups } = await services.search.search('pricing', { delayMs: 0 });
    expect(groups.length).toBeGreaterThan(0);
  });

  it('reads the legacy recents of this user only from LocalPrefs', () => {
    localStorage.setItem(RECENT_KEY, JSON.stringify({ user: services.user.id, refs: ['T-205'] }));
    expect(services.prefs.recentRefs()).toEqual(['T-205']);
    services.prefs.clearRecentRefs();
    expect(services.prefs.recentRefs()).toEqual([]);
  });

  it('keeps visits in memory in the stub API', async () => {
    await services.api.recordVisit('T-205');
    await services.api.recordVisit('T-226');
    await services.api.recordVisit('T-205');
    expect((await services.api.listVisits()).items.map((i) => i.ref)).toEqual(['T-205', 'T-226']);
  });
});

describe('mock data stays out of the initial chunk', () => {
  const sources = {
    'services.ts': servicesSource,
    'mocks/resolver.ts': resolverSource,
    'mocks/search.ts': searchSource,
    'mocks/user.ts': userSource,
  };
  it.each(Object.entries(sources))(
    '%s imports the fixtures only through a dynamic import()',
    (_file, source) => {
      const staticImport = /^\s*import\s+(?!type\b)[^;]*from\s+['"][^'"]*fixtures['"]/m;
      expect(source).not.toMatch(staticImport);
    },
  );

  it('the resolver and the search provider do load the fixtures dynamically', () => {
    expect(resolverSource).toMatch(/import\(['"]\.\/fixtures['"]\)/);
    expect(searchSource).toMatch(/import\(['"]\.\/fixtures['"]\)/);
  });
});

describe('createShellServices (plan D9, C2)', () => {
  const bootstrap: Bootstrap = {
    user: {
      id: 'u-tom',
      email: 'tom@wrapt.example',
      handle: '@tom',
      display_name: 'Tom Becker',
      avatar_url: null,
      timezone: 'UTC',
    },
    role: 'member',
    data_classes: ['crm.pii', 'revenue'],
    csrf_token: 'csrf',
    settings: {},
    features: ['beta-search'],
    release: { version: '2026.10.23', min_client_version: '2026.10.01' },
    environment: { name: 'staging', data_mode: 'sample' },
    telemetry: { dsn: null },
    modules: ['tasks'],
    preferences: mockBootstrap.preferences,
    isolation: false,
    projects: mockBootstrap.projects,
    onboarding: { state: 'done' },
  };
  const api = createStubApi();

  it('maps the user, data classes, features, environment and release from bootstrap', () => {
    const services = createShellServices(bootstrap, { api, release: '2026.10.20' });
    expect(services.user).toEqual({
      id: 'u-tom',
      name: 'Tom Becker',
      handle: '@tom',
      role: 'member',
      dataClasses: ['dc:crm.pii', 'dc:revenue'],
    });
    expect(services.features).toEqual(['beta-search']);
    expect(services.environment).toEqual({
      name: 'staging',
      release: '2026.10.23',
      data_mode: 'sample',
    });
    expect(services.release).toBe('2026.10.20');
    expect(services.bootstrap).toBe(bootstrap);
    expect(services.api).toBe(api);
  });

  it('is not pending when the bootstrap has no onboarding block, or is done', () => {
    expect(createShellServices(bootstrap, { api }).onboarding?.isPending()).toBe(false);
    const done = { ...bootstrap, onboarding: { state: 'done' } } as Bootstrap;
    expect(createShellServices(done, { api }).onboarding?.isPending()).toBe(false);
  });

  it('is pending from bootstrap.onboarding.state and cleared by complete (ADR-0109)', () => {
    const pending = { ...bootstrap, onboarding: { state: 'pending' } } as Bootstrap;
    const services = createShellServices(pending, { api });
    expect(services.onboarding?.isPending()).toBe(true);
    services.onboarding?.complete();
    expect(services.onboarding?.isPending()).toBe(false);
  });

  it('resolves refs over the API, not with the in-process mock (D25)', async () => {
    const request = vi.fn(() =>
      Promise.resolve({
        data: {
          ref: 'T-205',
          canonical_ref: 'T-205',
          id: null,
          module: 'tasks',
          entity_type: 'task',
          title: 'From the server',
          chip_state: null,
          state: 'active',
          url: '/tasks/T-205',
        },
        response: new Response(null),
      }),
    );
    const services = createShellServices(bootstrap, {
      api: createStubApi({ request: request as never }),
    });
    expect((await services.refs.resolve('T-205')).title).toBe('From the server');
    expect(request).toHaveBeenCalledWith(
      'GET',
      '/api/v1/refs/{ref}',
      expect.objectContaining({ pathParams: { ref: 'T-205' } }),
    );
  });

  it('searches over the API, not with the in-process mock (D16)', async () => {
    const request = vi.fn(() =>
      Promise.resolve({
        data: {
          groups: [
            {
              kind: 'task',
              total_estimate: 1,
              next_cursor: null,
              items: [
                {
                  ref: 'T-1',
                  kind: 'task',
                  title: 'From the server',
                  highlights: {},
                  chip: {},
                  score: 1,
                },
              ],
            },
          ],
        },
        response: new Response(null),
      }),
    );
    const services = createShellServices(bootstrap, {
      api: createStubApi({ request: request as never }),
    });
    const { groups } = await services.search.search('server', { limit: 5, kinds: ['task'] });
    expect(groups[0]?.items[0]?.title).toBe('From the server');
    expect(request).toHaveBeenCalledTimes(1);
    const [method, path, options] = request.mock.calls[0] as unknown as [
      string,
      string,
      { query: unknown },
    ];
    expect([method, path]).toEqual(['GET', '/api/v1/search']);
    expect(options.query).toEqual({ q: 'server', kinds: 'task', limit: 5, group: 'kind' });
  });

  it('builds the registry from enabled modules only', () => {
    const none = createShellServices({ ...bootstrap, modules: [] }, { api });
    expect(none.registry.modules).toEqual([]);
    const some = createShellServices(bootstrap, { api });
    expect(some.registry.modules.map((m) => m.id)).toEqual(['tasks']);
    const fixtures = createShellServices(
      { ...bootstrap, modules: ['tasks', 'meetings'] },
      { api, modules: fixtureModules },
    );
    expect(fixtures.registry.modules.map((m) => m.id)).toEqual(['tasks', 'meetings']);
    expect(fixtures.registry.refSpecFor('T')?.prefix).toBe('T');
    expect(fixtures.registry.refSpecFor('C')).toBeUndefined();
  });

  it('keeps every module when bootstrap does not list modules', () => {
    const withoutModules = Object.fromEntries(
      Object.entries(bootstrap).filter(([key]) => key !== 'modules'),
    ) as unknown as Bootstrap;
    const services = createShellServices(withoutModules, { api });
    expect(services.registry.modules.map((m) => m.id)).toEqual([
      'tasks',
      'notes',
      'boards',
      'threads',
      'loops',
      'meetings',
      'web',
      'product',
      'revenue',
      'ab',
      'crm',
      'campaigns',
    ]);
  });

  it('drops a tab whose parent module is disabled', () => {
    const manifests = fixtureModules.map((m) =>
      m.id === 'loops'
        ? { ...m, nav: { placement: 'tab', parent: 'threads', order: 20 } as const }
        : m,
    );
    const ids = manifests.map((m) => m.id);
    const kept = enabledManifests(
      manifests,
      ids.filter((id) => id !== 'threads'),
    );
    expect(kept.map((m) => m.id)).not.toContain('threads');
    expect(kept.map((m) => m.id)).not.toContain('loops');
    expect(enabledManifests(manifests, undefined)).toHaveLength(manifests.length);
  });

  it('keeps a tab whose parent module is not built yet (Loops before Threads)', () => {
    const manifests = fixtureModules
      .filter((m) => m.id !== 'threads')
      .map((m) =>
        m.id === 'loops'
          ? { ...m, nav: { placement: 'tab', parent: 'threads', order: 20 } as const }
          : m,
      );
    const kept = enabledManifests(
      manifests,
      manifests.map((m) => m.id),
    );
    expect(kept.map((m) => m.id)).toContain('loops');
  });
});
