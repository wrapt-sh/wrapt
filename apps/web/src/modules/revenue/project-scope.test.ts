import { QueryClient } from '@tanstack/react-query';
import { auxKey, listKey, unwrap, type FetchResultLike } from '@wrapt/api-client/query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { summaryQuery } from './api';
import { moduleRequest } from './project-scope';

// Transport and project are the two seams: `currentProjectSlug` is the PJ2 store's answer, and
// `moduleRequest` records what would go to the server. Key factories are the real ones.
const seam = vi.hoisted(() => ({
  slug: undefined as string | undefined,
  request: vi.fn(),
}));

vi.mock('@/shell/sdk', async (importOriginal) => {
  const sdk = await importOriginal<typeof import('@/shell/sdk')>();
  const run = <T>(fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>) => ({
    queryFn: async ({ signal }: { signal: AbortSignal }) => unwrap(await fetch(signal)),
  });
  return {
    ...sdk,
    currentProjectSlug: () => seam.slug,
    moduleRequest: seam.request,
    auxQueryOptions: <T>(args: {
      module: 'ab' | 'product' | 'revenue' | 'web';
      name: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => ({ queryKey: auxKey(args.module, args.name, args.params), ...run(args.fetch) }),
    listQueryOptions: <T>(args: {
      module: 'ab' | 'product' | 'revenue' | 'web';
      collection: string;
      params?: unknown;
      fetch: (signal: AbortSignal) => Promise<FetchResultLike<T>>;
    }) => ({
      queryKey: listKey(args.module, args.collection, args.params),
      ...run(args.fetch),
    }),
  };
});

/** What the fake server answers: the rows belong to the project asked for. */
function answer(_method: string, _path: string, options?: { query?: Record<string, unknown> }) {
  const project = typeof options?.query?.project === 'string' ? options.query.project : 'none';
  return Promise.resolve({
    data: { items: [{ id: `row-of-${project}` }] },
    response: new Response(),
  });
}

beforeEach(() => {
  seam.slug = undefined;
  seam.request.mockReset();
  seam.request.mockImplementation(answer);
});

const client = () => new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } });
const lastQuery = (): Record<string, unknown> | undefined =>
  (seam.request.mock.calls.at(-1)?.[2] as { query?: Record<string, unknown> } | undefined)?.query;

describe('Revenue project plumbing (PJ7, ADR-0112)', () => {
  it('sends the current project while isolation is on and keys the query by it', async () => {
    seam.slug = 'growth';
    const options = summaryQuery('all');
    expect(JSON.stringify(options.queryKey)).toContain('"project":"growth"');
    await client().query(options);
    expect(seam.request).toHaveBeenCalledWith('GET', '/api/v1/revenue/summary', expect.anything());
    expect(lastQuery()?.project).toBe('growth');
  });

  it('sends nothing and keeps the old key while isolation is off', async () => {
    seam.slug = undefined;
    const options = summaryQuery('all');
    expect(JSON.stringify(options.queryKey)).not.toContain('project');
    await client().query(options);
    expect(lastQuery() ?? {}).not.toHaveProperty('project');
  });

  it('refetches after a project switch and never serves the other project’s rows', async () => {
    const cache = client();
    seam.slug = 'growth';
    const first = await cache.query(summaryQuery('all'));
    expect(first).toEqual({ items: [{ id: 'row-of-growth' }] });

    seam.slug = 'platform';
    const optionsB = summaryQuery('all');
    expect(cache.getQueryData(optionsB.queryKey)).toBeUndefined();
    const second = await cache.query(optionsB);
    expect(second).toEqual({ items: [{ id: 'row-of-platform' }] });
    expect(seam.request).toHaveBeenCalledTimes(2);

    // Back in the first project its own rows are still cached, and no request is made.
    seam.slug = 'growth';
    expect(await cache.query(summaryQuery('all'))).toEqual(first);
    expect(seam.request).toHaveBeenCalledTimes(2);
  });

  it('adds `project` to the writes that take it, and only to those', async () => {
    seam.slug = 'growth';
    await moduleRequest('POST', '/api/v1/revenue/sources', { body: {} });
    expect((seam.request.mock.calls.at(-1)?.[2] as { query?: unknown }).query).toEqual({
      project: 'growth',
    });
    await moduleRequest('GET', '/api/v1/revenue/status', {});
    expect((seam.request.mock.calls.at(-1)?.[2] as { query?: unknown }).query).toEqual({
      project: 'growth',
    });
    await moduleRequest('GET', '/api/v1/revenue/sources', {});
    expect((seam.request.mock.calls.at(-1)?.[2] as { query?: unknown }).query).toEqual({
      project: 'growth',
    });
    await moduleRequest('GET', '/api/v1/revenue/methodology', {});
    expect((seam.request.mock.calls.at(-1)?.[2] as { query?: unknown }).query).toBeUndefined();
    seam.slug = undefined;
    await moduleRequest('POST', '/api/v1/revenue/sources', { body: {} });
    expect((seam.request.mock.calls.at(-1)?.[2] as { query?: unknown }).query).toBeUndefined();
  });

  it('sends the project with the source commands, customer detail and seat settings (PJ8h)', async () => {
    seam.slug = 'growth';
    const calls = [
      ['POST', '/api/v1/revenue/sources/{key}:pause'],
      ['POST', '/api/v1/revenue/sources/{key}:resume'],
      ['POST', '/api/v1/revenue/sources/{key}:pull'],
      ['POST', '/api/v1/revenue/sources/{key}:backfill'],
      ['POST', '/api/v1/revenue/sources/{key}:replay'],
      ['GET', '/api/v1/revenue/customers/{source}/{customer_id}'],
      ['POST', '/api/v1/revenue/customers/{source}/{customer_id}:link'],
      ['POST', '/api/v1/revenue/customers/{source}/{customer_id}:unlink'],
      ['POST', '/api/v1/revenue/customers/{source}/{customer_id}:acceptSuggestion'],
      ['GET', '/api/v1/revenue/seat-settings/{source}'],
      ['PATCH', '/api/v1/revenue/seat-settings/{source}'],
    ] as const;
    for (const [method, path] of calls) {
      await moduleRequest(method, path, {});
      expect(lastQuery()).toEqual({ project: 'growth' });
    }
  });
});
