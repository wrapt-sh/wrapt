import { parseQueryKey } from '@wrapt/api-client/query';
import { describe, expect, it } from 'vitest';
import { createStoryApi } from '@/shell/states/story-support';
import { catalogQuery, connectionsQuery, CONNECTIONS_POLL_MS } from './queries';

describe('integrations queries (plan D6a, D6b)', () => {
  const api = createStoryApi({});

  it('use canonical shell aux keys', () => {
    expect(parseQueryKey(catalogQuery(api).queryKey)).toEqual({
      kind: 'aux',
      module: 'shell',
      name: 'integrations_catalog',
    });
    expect(parseQueryKey(connectionsQuery(api).queryKey)).toEqual({
      kind: 'aux',
      module: 'shell',
      name: 'integrations_connections',
    });
  });

  it('polls the connections every 30 s only while the tab is visible', () => {
    const options = connectionsQuery(api);
    expect(CONNECTIONS_POLL_MS).toBe(30_000);
    expect(options.refetchInterval).toBe(30_000);
    expect(options.refetchIntervalInBackground).toBe(false);
    expect(options.refetchOnWindowFocus).toBe(true);
    expect('refetchInterval' in catalogQuery(api)).toBe(false);
  });
});
