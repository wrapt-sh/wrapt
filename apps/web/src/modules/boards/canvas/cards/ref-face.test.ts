import { QueryClient } from '@tanstack/react-query';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { boardItem } from '../test-support';

vi.mock('@/shell/sdk', () => ({
  entityQuery: (ref: string) =>
    ref.startsWith('T-') ? { queryKey: ['tasks', 'entity', ref] } : undefined,
  useEntity: vi.fn(),
}));

const { cacheCardFace, entityTitle, resolvedFromCache } = await import('./ref-face');

const card = boardItem({ t: 'ref_card', d: { ref: 'T-205', title: 'Stored title' } });
let client: QueryClient;

beforeEach(() => {
  client = new QueryClient();
});

describe('the card face from the query cache (BD4 T4)', () => {
  it('reads the title of a payload', () => {
    expect(entityTitle({ title: 'A' })).toBe('A');
    expect(entityTitle({ name: 'B' })).toBe('B');
    expect(entityTitle(undefined)).toBeUndefined();
  });

  it('is unavailable for an unknown prefix and loading when nothing is cached', () => {
    expect(resolvedFromCache(client, 'X-1')).toEqual({ state: 'unavailable' });
    expect(resolvedFromCache(client, 'T-205')).toEqual({ state: 'loading' });
    expect(cacheCardFace(client)(card)).toEqual({ available: false, title: '' });
  });

  it('shows the live title of a readable entity', () => {
    client.setQueryData(['tasks', 'entity', 'T-205'], { version: 1, title: 'Live title' });
    expect(cacheCardFace(client)(card)).toEqual({ available: true, title: 'Live title' });
  });

  it('turns unavailable after a revocation, though the old payload is still cached', async () => {
    client.setQueryData(['tasks', 'entity', 'T-205'], { version: 1, title: 'Live title' });
    await client
      .query({
        queryKey: ['tasks', 'entity', 'T-205'],
        queryFn: () => Promise.reject(new Error('forbidden')),
        retry: false,
        staleTime: 0,
      })
      .catch(() => undefined);
    expect(cacheCardFace(client)(card)).toEqual({ available: false, title: '' });
  });
});
