import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { auxKey, listKey, unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import type { QueryKey } from '@tanstack/react-query';
import * as api from './api';

/*
 * ADR-0112: with isolation on the server wants `project` (the slug) on the project-scoped task
 * endpoints. The module reads the current project once per request, sends it, and keeps it in the
 * query key so another project's cached rows are never shown. Without a project nothing is added.
 */

const project = vi.hoisted(() => ({ slug: undefined as string | undefined }));
vi.mock('@/shell/sdk', async (importOriginal) => {
  const sdk = await importOriginal<typeof import('@/shell/sdk')>();
  const options = <T>(
    queryKey: QueryKey,
    fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>,
  ) => ({
    queryKey,
    queryFn: async ({ signal }: { signal: AbortSignal }) => unwrap(await fetch(signal)),
  });
  return {
    ...sdk,
    currentProjectSlug: () => project.slug,
    listQueryOptions: <T>(args: {
      module: 'tasks';
      collection: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(listKey(args.module, args.collection, args.params), args.fetch),
    auxQueryOptions: <T>(args: {
      module: 'tasks';
      name: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => options(auxKey(args.module, args.name, args.params), args.fetch),
    invalidateQueries: vi.fn(() => Promise.resolve()),
  };
});

interface Seen {
  method: string;
  path: string;
  search: URLSearchParams;
  body: unknown;
}
const seen: Seen[] = [];
const server = setupServer(
  http.all('/api/v1/*', async ({ request }) => {
    const text = await request.text();
    const url = new URL(request.url);
    seen.push({
      method: request.method,
      path: url.pathname,
      search: url.searchParams,
      body: text === '' ? undefined : (JSON.parse(text) as unknown),
    });
    return HttpResponse.json({ key: 'T-1', items: [], next_cursor: null });
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
beforeEach(() => {
  project.slug = undefined;
});
afterEach(() => {
  seen.length = 0;
});
afterAll(() => {
  server.close();
});

type Runnable = { queryKey: readonly unknown[]; queryFn: unknown };
const run = async (q: Runnable): Promise<void> => {
  await (q.queryFn as (c: { signal: AbortSignal }) => Promise<unknown>)({
    signal: new AbortController().signal,
  });
};

describe('tasks reads and creates carry the current project', () => {
  const reads: [string, string, () => Runnable][] = [
    ['POST', '/api/v1/tasks:query', () => api.taskListQuery({ limit: 10 })],
    ['POST', '/api/v1/tasks:query', () => api.groupChainQuery({ limit: 10 }, 'todo')],
    ['POST', '/api/v1/tasks:query', () => api.subtasksQuery('T-1')],
    ['POST', '/api/v1/tasks:query', () => api.typeCountsQuery()],
    ['POST', '/api/v1/tasks:query', () => api.suggestedCountQuery()],
    ['GET', '/api/v1/tasks/types', () => api.typesQuery()],
    ['GET', '/api/v1/tasks/labels', () => api.labelsQuery()],
  ];

  it.each(reads)('%s %s sends project=<slug> while isolation is on', async (method, path, q) => {
    project.slug = 'halcyon';
    await run(q());
    expect(seen).toHaveLength(1);
    expect([seen[0]?.method, seen[0]?.path]).toEqual([method, path]);
    expect(seen[0]?.search.get('project')).toBe('halcyon');
  });

  it.each(reads)('%s %s sends nothing while isolation is off', async (_method, _path, q) => {
    await run(q());
    expect(seen).toHaveLength(1);
    expect(seen[0]?.search.has('project')).toBe(false);
  });

  it.each(reads)('keys %s %s per project, and unchanged without one', (_method, _path, q) => {
    const none = q().queryKey;
    project.slug = 'halcyon';
    const halcyon = q().queryKey;
    project.slug = 'orchid';
    const orchid = q().queryKey;
    expect(halcyon).not.toEqual(none);
    expect(halcyon).not.toEqual(orchid);
    project.slug = undefined;
    expect(q().queryKey).toEqual(none);
  });

  it('creates a task and a label in the current project', async () => {
    project.slug = 'halcyon';
    await api.createTask({ title: 'A', type: 'task' }, 'k1');
    await api.createLabel({ name: 'bug' }, 'k2');
    expect(seen.map((r) => [r.method, r.path, r.search.get('project')])).toEqual([
      ['POST', '/api/v1/tasks', 'halcyon'],
      ['POST', '/api/v1/tasks/labels', 'halcyon'],
    ]);
  });

  it('creates without a project while isolation is off', async () => {
    await api.createTask({ title: 'A', type: 'task' }, 'k1');
    await api.createLabel({ name: 'bug' }, 'k2');
    expect(seen.map((r) => r.search.has('project'))).toEqual([false, false]);
  });

  it('does not add a project to requests addressed by key', async () => {
    project.slug = 'halcyon';
    await api.patchTask('T-1', {}, 'k3');
    await api.archiveTask('T-1', 'k4');
    expect(seen.map((r) => r.search.has('project'))).toEqual([false, false]);
  });
});
