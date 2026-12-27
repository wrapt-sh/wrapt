import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { installServer, requestsTo, respondWith } from '../components/test-kit';
import { useCompanyCurrency } from './useCompanyCurrency';

vi.mock('@/shell/sdk', async (importOriginal) => {
  const kit = await import('../components/test-kit');
  return kit.sdkMock(await importOriginal<Record<string, unknown>>());
});
vi.mock('@tanstack/react-router', async (importOriginal) => {
  const kit = await import('../components/test-kit');
  return kit.routerMock(await importOriginal<Record<string, unknown>>());
});

installServer();

const PATH = '/api/v1/campaigns/currency';

function setup() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
  return { client, ...renderHook(() => useCompanyCurrency(), { wrapper }) };
}

describe('useCompanyCurrency', () => {
  it('is unknown while loading: no currency, not ready, and no USD guess', async () => {
    respondWith(() => ({ body: { currency: 'EUR', other_currency_rows: null } }));
    const { result } = setup();
    expect(result.current.currency).toBeUndefined();
    expect(result.current.isReady).toBe(false);
    await waitFor(() => {
      expect(result.current.isReady).toBe(true);
    });
    expect(result.current.currency).toBe('EUR');
  });

  it('stays unknown after a failed read, and retry recovers it', async () => {
    let fail = true;
    respondWith(() =>
      fail
        ? { status: 500, body: { type: 'x', title: 'Server error', status: 500 } }
        : { body: { currency: 'EUR', other_currency_rows: null } },
    );
    const { result } = setup();
    await waitFor(() => {
      expect(requestsTo('GET', PATH)).toHaveLength(1);
    });
    await waitFor(() => {
      expect(result.current.currency).toBeUndefined();
    });
    expect(result.current.isReady).toBe(false);
    fail = false;
    act(() => {
      result.current.retry();
    });
    await waitFor(() => {
      expect(result.current.currency).toBe('EUR');
    });
    expect(result.current.isReady).toBe(true);
  });

  it('keeps a fetched value when a later refetch fails', async () => {
    let fail = false;
    respondWith(() =>
      fail
        ? { status: 500, body: { type: 'x', title: 'Server error', status: 500 } }
        : { body: { currency: 'EUR', other_currency_rows: null } },
    );
    const { result } = setup();
    await waitFor(() => {
      expect(result.current.currency).toBe('EUR');
    });
    fail = true;
    act(() => {
      result.current.retry();
    });
    await waitFor(() => {
      expect(requestsTo('GET', PATH)).toHaveLength(2);
    });
    expect(result.current.currency).toBe('EUR');
    expect(result.current.isReady).toBe(true);
  });
});
