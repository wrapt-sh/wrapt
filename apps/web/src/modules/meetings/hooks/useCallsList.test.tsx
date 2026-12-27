import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { act, renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { useCallsList } from './useCallsList';

const state = { project: 'alpha' as string | undefined };
const calls: { cursor: string | undefined; project: string | undefined }[] = [];

vi.mock('@/shell/sdk', () => ({
  useCurrentUser: () => ({ id: 'u1' }),
  useProjectSlug: () => state.project,
}));
vi.mock('../requests', () => ({
  meetingListQuery: (_filters: unknown, cursor?: string, project?: string) => {
    calls.push({ cursor, project });
    return {
      queryKey: ['meetings', 'list', project ?? null, cursor ?? null],
      queryFn: () =>
        Promise.resolve({ items: [], next_cursor: cursor === undefined ? 'c1' : null }),
    };
  },
  meetingSearchQuery: (text: string, project?: string) => ({
    queryKey: ['meetings', 'search', text, project ?? null],
    queryFn: () => Promise.resolve([]),
  }),
  meetingQuery: (key: string) => ({
    queryKey: ['meetings', 'entity', key],
    queryFn: () => Promise.resolve(undefined),
  }),
}));

describe('Calls list pagination', () => {
  beforeEach(() => {
    calls.length = 0;
    state.project = 'alpha';
  });

  it('drops the loaded cursors when the project changes', async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    const wrapper = ({ children }: { children: ReactNode }) => (
      <QueryClientProvider client={client}>{children}</QueryClientProvider>
    );
    const { result, rerender, unmount } = renderHook(() => useCallsList({}), { wrapper });
    await waitFor(() => {
      expect(result.current.hasMore).toBe(true);
    });
    act(() => {
      result.current.more();
    });
    await waitFor(() => {
      expect(calls).toContainEqual({ cursor: 'c1', project: 'alpha' });
    });

    calls.length = 0;
    state.project = 'beta';
    rerender();
    // The first page of the new project; the old project's cursor never goes to it.
    expect(calls).toContainEqual({ cursor: undefined, project: 'beta' });
    expect(calls).not.toContainEqual({ cursor: 'c1', project: 'beta' });
    unmount();
    client.clear();
  });
});
