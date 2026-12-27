import { QueryClient } from '@tanstack/react-query';
import { auxKey } from '@wrapt/api-client/query';
import { describe, expect, it, vi } from 'vitest';
import { invalidateCrm, invalidateCrmLive } from './api';

const state = vi.hoisted(() => ({ client: undefined as undefined | QueryClient }));

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
    state.client?.invalidateQueries(filters),
}));

function cached() {
  const client = new QueryClient();
  state.client = client;
  const key = auxKey('crm', 'directory-peek', { ref: 'C-12' });
  client.setQueryData(key, { merges: [] });
  return { client, key };
}

describe('the directory peek among the CRM reads', () => {
  it('is invalidated by invalidateCrm', async () => {
    const { client, key } = cached();
    await invalidateCrm(['C-12']);
    expect(client.getQueryState(key)?.isInvalidated).toBe(true);
  });

  it('is invalidated by invalidateCrmLive', async () => {
    const { client, key } = cached();
    await invalidateCrmLive([]);
    expect(client.getQueryState(key)?.isInvalidated).toBe(true);
  });
});
