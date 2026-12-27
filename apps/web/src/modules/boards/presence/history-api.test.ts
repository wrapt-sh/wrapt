import { describe, expect, it, vi } from 'vitest';

const request = vi.hoisted(() => vi.fn());

// No data layer here: `auxQueryOptions` is reduced to the key and fetch it is given, and
// `moduleRequest` records the call. (The request over MSW needs the app's data layer, which a
// module's tests do not reach.)
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  auxQueryOptions: (o: {
    module: string;
    name: string;
    params: string;
    fetch: (signal: AbortSignal) => Promise<unknown>;
  }) => ({
    queryKey: [o.module, 'aux', o.name, o.params],
    queryFn: ({ signal }: { signal: AbortSignal }) => o.fetch(signal),
  }),
  moduleRequest: request,
}));

const { viewerHistoryQuery: query } = await import('./history-api');

/** The reduced options of the mock above. */
const viewerHistoryQuery = (ref: string, range: 'day' | 'week' | 'month') =>
  query(ref, range) as unknown as {
    queryKey: string[];
    queryFn: (context: { signal: AbortSignal }) => Promise<unknown>;
  };

describe('viewerHistoryQuery', () => {
  it('keys by the board and the range, and asks for both', async () => {
    const options = viewerHistoryQuery('B-7', 'week');
    expect(options.queryKey).toContain('B-7:week');
    expect(viewerHistoryQuery('B-7', 'day').queryKey).not.toEqual(options.queryKey);
    expect(viewerHistoryQuery('B-8', 'week').queryKey).not.toEqual(options.queryKey);
    request.mockResolvedValue({ range: 'week', step_seconds: 3600, items: [] });
    const signal = new AbortController().signal;
    await options.queryFn({ signal });
    expect(request).toHaveBeenCalledWith('GET', '/api/v1/boards/{key}/viewers/history', {
      pathParams: { key: 'B-7' },
      query: { range: 'week' },
      signal,
    });
  });
});
