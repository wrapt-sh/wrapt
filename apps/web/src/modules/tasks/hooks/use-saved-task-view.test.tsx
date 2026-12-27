import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { savedTaskViewsQuery } from '../api';
import type { SavedTaskView } from '../types';
import { taskSearchSchema, type TaskSearch } from './task-search';
import { useSavedTaskView } from './use-saved-task-view';

const saved: SavedTaskView = {
  id: 'saved-tasks',
  query: {
    filter: { field: 'priority', op: 'eq', value: 'medium' },
    group_by: { field: 'priority', per_group_limit: 100 },
    sort: [{ field: 'updated_at', dir: 'desc' }],
  },
  layout: { view: 'list', base_view: 'all_open' },
};

describe('Saved task view hydration (M3)', () => {
  it.each([
    [{}, 'priority:medium'],
    [{ q: undefined }, 'priority:medium'],
    [{ q: '' }, ''],
    [{ q: 'priority:high' }, 'priority:high'],
  ] satisfies [Partial<TaskSearch>, string][])(
    'restores the saved filter only when q is absent: %j',
    (override, expected) => {
      const client = new QueryClient({ defaultOptions: { queries: { staleTime: Infinity } } });
      client.setQueryData(savedTaskViewsQuery().queryKey, { items: [saved], next_cursor: null });
      const onChange = vi.fn();
      const search = taskSearchSchema.parse({ saved: saved.id, ...override });
      const { result, unmount } = renderHook(() => useSavedTaskView(search, onChange), {
        wrapper: ({ children }: { children: ReactNode }) => (
          <QueryClientProvider client={client}>{children}</QueryClientProvider>
        ),
      });
      expect(result.current.ready).toBe(true);
      expect(result.current.search).toMatchObject({
        saved: saved.id,
        q: expected,
        group: 'priority',
        order: 'updated_at',
      });
      expect(onChange).toHaveBeenCalledWith(expect.objectContaining({ q: expected }));
      unmount();
      client.clear();
    },
  );
});
