import { entityKey } from '@wrapt/api-client/query';
import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it } from 'vitest';
import { useKnownTasks } from './use-known-tasks';
import { groupLabel } from '../model/groups';
import { storyRows, storyTypes, storyViewer } from '../components/story-data';

describe('known parent titles', () => {
  it('includes a parent already cached by another task panel without requesting it again', () => {
    const client = new QueryClient();
    client.setQueryData(entityKey('tasks', 'T-99'), { key: 'T-99', title: 'Launch checklist' });
    const { result, unmount } = renderHook(() => useKnownTasks(storyRows), {
      wrapper: ({ children }: { children: ReactNode }) => (
        <QueryClientProvider client={client}>{children}</QueryClientProvider>
      ),
    });
    expect(groupLabel('T-99', 'parent', storyViewer, storyTypes, result.current)).toBe(
      'T-99 · Launch checklist',
    );
    unmount();
    client.clear();
  });
});
