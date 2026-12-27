import { act, waitFor } from '@testing-library/react';
import { http, HttpResponse } from 'msw';
import { afterEach, describe, expect, it } from 'vitest';
import { setModuleApi } from '@/data/module-api';
import { deferred } from '@/test/data-layer';
import { commentsServer, mountComments, setupCommentTests } from '../comments/test-helpers';
import { searchPeople } from './search';

setupCommentTests();
afterEach(() => {
  setModuleApi(undefined);
});

async function start() {
  const app = await mountComments(null);
  setModuleApi(app.services.api);
  return app;
}

describe('searchPeople editor adapter', () => {
  it('returns the PersonSuggestion shape through the data layer and reuses its cache', async () => {
    const { queryClient } = await start();
    let requests = 0;
    commentsServer.events.on('request:start', ({ request }) => {
      if (new URL(request.url).pathname === '/api/v1/users') requests++;
    });
    const result = await searchPeople('ma', new AbortController().signal);
    expect(result).toEqual([
      { user_id: '0192f3a0-0000-7000-8000-000000000001', handle: '@maya', name: 'Maya Lind' },
    ]);
    expect(await searchPeople('ma', new AbortController().signal)).toEqual(result);
    expect(requests).toBe(1);
    expect(
      queryClient
        .getQueryCache()
        .getAll()
        .some((query) => query.queryKey[2] === 'people'),
    ).toBe(true);
  });

  it('returns at most eight active people even if a transport sends more', async () => {
    await start();
    commentsServer.use(
      http.get('/api/v1/users', () =>
        HttpResponse.json({
          items: Array.from({ length: 12 }, (_, i) => ({
            id: String(i),
            handle: `@person${String(i)}`,
            display_name: `Person ${String(i)}`,
            avatar_url: null,
            active: i !== 0,
          })),
          next_cursor: null,
        }),
      ),
    );
    const result = await searchPeople('', new AbortController().signal);
    expect(result).toHaveLength(8);
    expect(result.some((person) => person.user_id === '0')).toBe(false);
  });

  it('rejects immediately with AbortError when already aborted, even with a cached answer', async () => {
    await start();
    await searchPeople('ma', new AbortController().signal);
    const controller = new AbortController();
    controller.abort();
    await expect(searchPeople('ma', controller.signal)).rejects.toMatchObject({
      name: 'AbortError',
    });
  });

  it('aborts an in-flight directory request and rejects with AbortError before a late response', async () => {
    await start();
    const held = deferred<undefined>();
    let signal: AbortSignal | undefined;
    commentsServer.use(
      http.get('/api/v1/users', async ({ request }) => {
        signal = request.signal;
        await held.promise;
        return HttpResponse.json({ items: [], next_cursor: null });
      }),
    );
    const controller = new AbortController();
    const result = searchPeople('slow', controller.signal);
    const rejected = expect(result).rejects.toMatchObject({ name: 'AbortError' });
    await waitFor(() => {
      expect(signal).toBeDefined();
    });
    act(() => {
      controller.abort();
    });
    await rejected;
    expect(signal?.aborted).toBe(true);
    held.resolve(undefined);
  });
});
