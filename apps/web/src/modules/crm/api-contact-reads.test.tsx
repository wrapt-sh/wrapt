import { QueryClient } from '@tanstack/react-query';
import { entityKey } from '@wrapt/api-client/query';
import { describe, expect, it, vi } from 'vitest';
import { invalidateCrm } from './api';

const state = vi.hoisted(() => ({ client: undefined as undefined | QueryClient }));

vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  invalidateQueries: (filters: Parameters<QueryClient['invalidateQueries']>[0]) =>
    state.client?.invalidateQueries(filters),
}));

describe('the shell reads of a contact among the CRM reads', () => {
  it('invalidateCrm refreshes those of the contacts it is told about, and no other', async () => {
    const client = new QueryClient();
    state.client = client;
    const [changed, other] = [entityKey('shell', 'C-12'), entityKey('shell', 'C-13')];
    client.setQueryData(changed, { merges: [] });
    client.setQueryData(other, { merges: [] });
    await invalidateCrm(['C-12']);
    expect(client.getQueryState(changed)?.isInvalidated).toBe(true);
    expect(client.getQueryState(other)?.isInvalidated).toBe(false);
  });
});
