import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { createNote, createSpace, recentQuery, spacesQuery, treeQuery } from './requests';

/*
 * ADR-0112: with isolation on the server wants `project` (the slug) on the project-scoped Notes
 * endpoints. The slug is read once per request, sent as a query parameter and kept in the query
 * key; without a project nothing is added.
 */

const project = vi.hoisted(() => ({ slug: undefined as string | undefined }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  currentProjectSlug: () => project.slug,
}));

interface Seen {
  method: string;
  path: string;
  search: URLSearchParams;
}
const seen: Seen[] = [];
const server = setupServer(
  http.all('/api/v1/*', ({ request }) => {
    const url = new URL(request.url);
    seen.push({ method: request.method, path: url.pathname, search: url.searchParams });
    return HttpResponse.json({ key: 'N-1', id: 's1', items: [], next_cursor: null });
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

describe('notes reads and creates carry the current project', () => {
  const reads: [string, () => Runnable][] = [
    ['/api/v1/notes/spaces', () => spacesQuery()],
    ['/api/v1/notes/spaces/s1/tree', () => treeQuery('s1')],
    ['/api/v1/notes', () => recentQuery()],
  ];

  it.each(reads)('GET %s sends project=<slug> while isolation is on', async (path, q) => {
    project.slug = 'halcyon';
    await run(q());
    expect(seen).toHaveLength(1);
    expect(seen[0]?.path).toBe(path);
    expect(seen[0]?.search.get('project')).toBe('halcyon');
  });

  it.each(reads)('GET %s sends nothing while isolation is off', async (_path, q) => {
    await run(q());
    expect(seen[0]?.search.has('project')).toBe(false);
  });

  it.each(reads)('keys %s per project, and unchanged without one', (_path, q) => {
    const none = q().queryKey;
    project.slug = 'halcyon';
    const halcyon = q().queryKey;
    project.slug = 'orchid';
    expect(halcyon).not.toEqual(none);
    expect(halcyon).not.toEqual(q().queryKey);
    project.slug = undefined;
    expect(q().queryKey).toEqual(none);
  });

  it('creates a page and a space in the current project', async () => {
    project.slug = 'halcyon';
    await createNote({ title: 'Plan' } as Parameters<typeof createNote>[0], 'k1');
    await createSpace({ name: 'Eng' } as Parameters<typeof createSpace>[0], 'k2');
    expect(seen.map((r) => [r.method, r.path, r.search.get('project')])).toEqual([
      ['POST', '/api/v1/notes', 'halcyon'],
      ['POST', '/api/v1/notes/spaces', 'halcyon'],
    ]);
  });

  it('creates without a project while isolation is off', async () => {
    await createNote({ title: 'Plan' } as Parameters<typeof createNote>[0], 'k1');
    expect(seen[0]?.search.has('project')).toBe(false);
  });
});
