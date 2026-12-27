import { setItemStyle } from '@wrapt/board-engine';
import { act, renderHook } from '@testing-library/react';
import { describe, expect, it, vi } from 'vitest';
import { useStoreChange } from './store-hooks';
import { itemId, makeBoardStore } from './test-support';

describe('useStoreChange (doc slice by revision)', () => {
  function setup() {
    const store = makeBoardStore([
      { n: 1, x: 0, y: 0 },
      { n: 2, x: 200, y: 0 },
    ]);
    const hook = renderHook(() => useStoreChange(store, 'doc'));
    return { store, hook };
  }

  it('bumps once per document change', () => {
    const { store, hook } = setup();
    const start = hook.result.current;
    act(() => {
      setItemStyle(store, [itemId(1)], { color: 'blue' });
    });
    expect(hook.result.current).toBe(start + 1);
    act(() => {
      setItemStyle(store, [itemId(2)], { color: 'green' });
    });
    expect(hook.result.current).toBe(start + 2);
  });

  it('does not bump on a viewport move or a selection change', () => {
    const { store, hook } = setup();
    const start = hook.result.current;
    act(() => {
      store.setViewport({ x: 10, y: 20, zoom: 2 });
    });
    act(() => {
      store.select([itemId(1)]);
    });
    expect(hook.result.current).toBe(start);
  });

  it('does not read the sorted items when a change arrives', () => {
    const { store } = setup();
    const spy = vi.spyOn(store, 'sortedItems');
    act(() => {
      setItemStyle(store, [itemId(1)], { color: 'blue' });
    });
    act(() => {
      store.setViewport({ x: 5, y: 5, zoom: 1 });
    });
    expect(spy).not.toHaveBeenCalled();
  });
});
