import { QueryClient } from '@tanstack/react-query';
import { describe, expect, it } from 'vitest';
import { seedQuery } from './seed-query';

describe('seedQuery', () => {
  it('seeds a query and leaves it fresh when nothing invalidated it', () => {
    const client = new QueryClient();
    seedQuery(client, ['a'], { v: 1 });
    expect(client.getQueryData(['a'])).toEqual({ v: 1 });
    expect(client.getQueryState(['a'])?.isInvalidated).toBe(false);
  });

  it('keeps an invalidation that arrived before the seed', async () => {
    const client = new QueryClient();
    client.getQueryCache().build(client, { queryKey: ['a'] });
    await client.invalidateQueries({ queryKey: ['a'], refetchType: 'none' });
    expect(client.getQueryState(['a'])?.isInvalidated).toBe(true);
    seedQuery(client, ['a'], { v: 1 });
    expect(client.getQueryData(['a'])).toEqual({ v: 1 });
    expect(client.getQueryState(['a'])?.isInvalidated).toBe(true);
  });
});
