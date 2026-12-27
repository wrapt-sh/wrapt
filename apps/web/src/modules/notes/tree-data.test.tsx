import { QueryClient, QueryClientProvider } from '@tanstack/react-query';
import { renderHook, waitFor } from '@testing-library/react';
import type { ReactNode } from 'react';
import { describe, expect, it, vi } from 'vitest';
import { spaceRowId } from './tree-model';
import { useSpacePages } from './tree-data';
import { treeUiStoreFor } from './tree-state';

const world = vi.hoisted(() => ({ spaces: [] as { id: string }[], fetched: [] as string[] }));

vi.mock('./requests', () => ({
  spacesQuery: () => ({
    queryKey: ['notes', 'spaces'],
    queryFn: () => ({ items: world.spaces, next_cursor: null }),
  }),
  treeQuery: (id: string) => ({
    queryKey: ['notes', 'tree', id],
    queryFn: () => {
      world.fetched.push(id);
      return { items: [] };
    },
  }),
}));

function setup(total: number, expanded: number) {
  world.spaces = Array.from({ length: total }, (_, n) => ({ id: `space-${String(n)}` }));
  world.fetched = [];
  const client = new QueryClient();
  const ids = world.spaces.map((s) => s.id);
  treeUiStoreFor(client).update((previous) => {
    const expansion = new Map(previous.expansion);
    ids.forEach((id, n) => expansion.set(spaceRowId(id), n < expanded));
    return { ...previous, expansion };
  });
  const wrapper = ({ children }: { children: ReactNode }) => (
    <QueryClientProvider client={client}>{children}</QueryClientProvider>
  );
  return { ids, wrapper };
}

describe('useSpacePages requests the trees of expanded spaces only (PF-20)', () => {
  it.each([3, 30])('with %i spaces and two expanded', async (total) => {
    const { ids, wrapper } = setup(total, 2);
    const { result } = renderHook(() => useSpacePages(), { wrapper });
    await waitFor(() => {
      expect(result.current.spaces).toHaveLength(total);
      expect(world.fetched).toHaveLength(2);
    });
    expect([...world.fetched].sort()).toEqual(ids.slice(0, 2).sort());
  });

  it('loads every tree when a dialog asks for all of them', async () => {
    const { ids, wrapper } = setup(5, 1);
    const { result } = renderHook(() => useSpacePages({ all: true }), { wrapper });
    await waitFor(() => {
      expect(new Set(world.fetched)).toEqual(new Set(ids));
    });
    expect(result.current.spaces).toHaveLength(5);
  });
});
