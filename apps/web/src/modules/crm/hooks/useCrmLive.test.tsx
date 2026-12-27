import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { listKey } from '@wrapt/api-client/query';

const live = vi.hoisted(() => ({ invalidate: vi.fn(() => Promise.resolve()) }));
vi.mock('@/shell/sdk', async (importOriginal) => ({
  ...(await importOriginal<typeof import('@/shell/sdk')>()),
  currentProjectSlug: () => undefined,
  listQueryOptions: (args: { module: 'crm'; collection: string; params?: unknown }) => ({
    queryKey: listKey(args.module, args.collection, args.params),
    queryFn: () => Promise.resolve({ items: [] }),
  }),
}));
vi.mock('../api', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../api')>()),
  invalidateCrmLive: live.invalidate,
}));

import { companiesWatchQuery, dealsWatchQuery, useCrmLive } from './useCrmLive';

let qc: QueryClient;
const wrapper = ({ children }: { children: ReactNode }) => (
  <QueryClientProvider client={qc}>{children}</QueryClientProvider>
);

beforeEach(() => {
  qc = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  live.invalidate.mockClear();
});

async function mounted() {
  renderHook(
    () => {
      useCrmLive();
    },
    { wrapper },
  );
  await waitFor(() => {
    expect(qc.getQueryState(dealsWatchQuery().queryKey)?.dataUpdatedAt).toBeGreaterThan(0);
    expect(qc.getQueryState(companiesWatchQuery().queryKey)?.dataUpdatedAt).toBeGreaterThan(0);
  });
}

describe('useCrmLive', () => {
  it('does nothing for the first load', async () => {
    await mounted();
    expect(live.invalidate).not.toHaveBeenCalled();
  });

  it('a deals frame refreshes the rest once, naming deals as already refreshed', async () => {
    await mounted();
    qc.setQueryData(dealsWatchQuery().queryKey, { items: [] }, { updatedAt: Date.now() + 5000 });
    await waitFor(() => {
      expect(live.invalidate).toHaveBeenCalledTimes(1);
    });
    expect(live.invalidate).toHaveBeenCalledWith(['deals']);
  });

  it('a companies frame names companies', async () => {
    await mounted();
    qc.setQueryData(
      companiesWatchQuery().queryKey,
      { items: [] },
      { updatedAt: Date.now() + 5000 },
    );
    await waitFor(() => {
      expect(live.invalidate).toHaveBeenCalledTimes(1);
    });
    expect(live.invalidate).toHaveBeenCalledWith(['companies']);
  });
});
