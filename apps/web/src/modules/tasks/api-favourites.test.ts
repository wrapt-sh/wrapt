import { http, HttpResponse } from 'msw';
import { setupServer } from 'msw/node';
import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from 'vitest';
import { auxKey } from '@wrapt/api-client/query';
import { invalidateQueries } from '@/shell/sdk';
import * as api from './api';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const sdk = await importOriginal<typeof import('@/shell/sdk')>();
  return {
    ...sdk,
    auxQueryOptions: (args: { module: 'tasks'; name: string; params?: unknown }) => ({
      queryKey: auxKey(args.module, args.name, args.params),
    }),
    invalidateQueries: vi.fn(() => Promise.resolve()),
  };
});

const seen: { method: string; path: string; key: string | null }[] = [];
const server = setupServer(
  http.all('/api/v1/*', ({ request }) => {
    const path = new URL(request.url).pathname;
    seen.push({ method: request.method, path, key: request.headers.get('Idempotency-Key') });
    return path.endsWith(':favourites')
      ? HttpResponse.json({ keys: ['T-2'] })
      : new HttpResponse(null, { status: 204 });
  }),
);
beforeAll(() => {
  server.listen({ onUnhandledFrame: 'error' });
});
afterEach(() => {
  seen.length = 0;
  vi.clearAllMocks();
});
afterAll(() => {
  server.close();
});

describe('Tasks favourites', () => {
  it('keys the favourites read as a tasks aux query', () => {
    expect(api.favouritesQuery().queryKey).toEqual(['tasks', 'aux', 'favourites']);
  });
  it('favourites and unfavourites with an idempotency key, then refreshes the favourites', async () => {
    await api.favouriteTask('T-1', 'k1');
    await api.unfavouriteTask('T-1', 'k2');
    expect(seen).toEqual([
      { method: 'POST', path: '/api/v1/tasks/T-1:favourite', key: 'k1' },
      { method: 'POST', path: '/api/v1/tasks/T-1:unfavourite', key: 'k2' },
    ]);
    expect(invalidateQueries).toHaveBeenCalledTimes(2);
    expect(invalidateQueries).toHaveBeenCalledWith({
      queryKey: api.favouritesQuery().queryKey,
      exact: true,
    });
  });
});
