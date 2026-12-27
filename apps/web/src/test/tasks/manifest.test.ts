import { QueryClient } from '@tanstack/react-query';
import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it } from 'vitest';
import { entityQuery } from '@/data/entity';
import { setDataLayer } from '@/data/current';
import { createDataLayer } from '@/data/layer';
import { MOCK_USERS } from '@/mocks/fixtures';
import { endMockSession, resetMockState, startMockSession } from '@/mocks/state';
import { buildMockTask } from '@/mocks/tasks';
import { modules } from '@/modules';
import { createModuleRegistry } from '@/shell/registry';

/**
 * What the module SDK promises a module (D19), proved on the Tasks manifest: the registry accepts
 * it with the app's modules, its ref routes to its screen, it offers its commands, and its entity
 * query uses the convention key and calls `GET /api/v1/<collection>/{key}`.
 */
const TASK = buildMockTask(1, 'Prepare the product demo');

const requests: { method: string; url: string }[] = [];
const server = setupServer(
  http.get('/api/v1/tasks/:key', ({ request }) => {
    requests.push({ method: request.method, url: new URL(request.url).pathname });
    return HttpResponse.json(TASK);
  }),
);

beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterAll(() => {
  server.close();
});
beforeEach(() => {
  sessionStorage.clear();
  resetMockState();
  requests.length = 0;
  const first = MOCK_USERS[0];
  if (!first) throw new Error('fixture user missing');
  startMockSession(first.user.id);
});
afterEach(() => {
  endMockSession();
  setDataLayer(undefined);
});

const manifest = modules[0];

describe('tasks manifest (module SDK, D19)', () => {
  it('is accepted by the registry together with the app modules', () => {
    expect(modules.map((m) => m.id)).toContain('tasks');
    const registry = createModuleRegistry(modules);
    expect(registry.modules.map((m) => m.id)).toContain('tasks');
    expect(registry.refSpecFor('T')?.kind).toBe('task');
  });

  it('declares the module as the plan says', () => {
    expect(manifest.id).toBe('tasks');
    expect(manifest.label).toBe('Tasks');
    expect(manifest.basePath).toBe('/tasks');
    expect(manifest.nav).toEqual({ placement: 'top', order: 20 });
    expect(manifest.refs[0]).toMatchObject({ prefix: 'T', kind: 'task', collection: 'tasks' });
    expect(Object.keys(manifest.search)).toEqual(['task']);
  });

  it('routes T-12 to /tasks/T-12', () => {
    const registry = createModuleRegistry(modules);
    const route = registry.routeForRef('T-12');
    expect(route).toEqual({ to: '/tasks/$key', params: { key: 'T-12' } });
    expect(route?.to.replace('$key', route.params?.['key'] ?? '')).toBe('/tasks/T-12');
  });

  it('offers the "New task" command', () => {
    expect(manifest.commands()).toEqual(
      expect.arrayContaining([
        expect.objectContaining({ id: 'tasks.new', title: 'New task', href: '/tasks?new=1' }),
      ]),
    );
  });

  it('builds the entity query with the convention key and calls GET /api/v1/tasks/{key}', async () => {
    const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    setDataLayer(
      createDataLayer(queryClient, {
        registry: createModuleRegistry(modules),
        viewer: () => ({ role: 'member', features: ['tasks.enabled'] }),
      }),
    );
    const options = entityQuery('T-1');
    if (!options) throw new Error('T-1 does not resolve to a query');
    const { queryKey } = options;
    expect(queryKey).toEqual(['tasks', 'entity', 'T-1']);
    if (!queryKey) throw new Error('no key');

    const data = await queryClient.query({ ...options, queryKey });
    expect(data).toMatchObject({ key: 'T-1', title: 'Prepare the product demo' });
    expect(requests).toEqual([{ method: 'GET', url: '/api/v1/tasks/T-1' }]);
  });
});
