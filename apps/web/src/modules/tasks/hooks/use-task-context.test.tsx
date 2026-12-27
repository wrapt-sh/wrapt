import { act, renderHook } from '@testing-library/react';
import type { ShortcutBinding } from '@/shell/sdk';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { writeTaskContext } from '../model/task-context';
import { useOpenTaskInContext, useTaskContext } from './use-task-context';

const navigate = vi.hoisted(() => vi.fn());
const bindings = vi.hoisted(() => new Map<string, unknown>());
vi.mock('@tanstack/react-router', () => ({
  useNavigate: () => navigate,
  useRouterState: () => undefined,
}));
vi.mock('@/shell/sdk', () => ({
  useShortcut: (binding: { id: string }) => {
    bindings.set(binding.id, binding);
  },
  usePeek: () => ({ ref: undefined }),
  useShortcutScope: () => undefined,
}));

beforeEach(() => {
  sessionStorage.clear();
  navigate.mockClear();
  bindings.clear();
});

const seed = (keys: string[]) =>
  writeTaskContext({ keys, layout: 'list', label: 'All open' }) ?? '';
const binding = (id: string) => bindings.get(id) as ShortcutBinding;

describe('useTaskContext', () => {
  it('gives the position, neighbours and navigates with the same ctx', () => {
    const ctx = seed(['T-1', 'T-2', 'T-3', 'T-4', 'T-5']);
    const { result } = renderHook(() => useTaskContext('T-2', ctx));
    expect(`${String(result.current.position)} / ${String(result.current.total)}`).toBe('2 / 5');
    expect(result.current.prevKey).toBe('T-1');
    expect(result.current.nextKey).toBe('T-3');
    act(() => {
      result.current.goNext();
    });
    expect(navigate).toHaveBeenCalledWith({
      to: '/tasks/$key',
      params: { key: 'T-3' },
      search: { ctx },
    });
    act(() => {
      result.current.goPrev();
    });
    expect(navigate).toHaveBeenLastCalledWith({
      to: '/tasks/$key',
      params: { key: 'T-1' },
      search: { ctx },
    });
  });
  it('stops at the ends', () => {
    const ctx = seed(['T-1', 'T-2']);
    const first = renderHook(() => useTaskContext('T-1', ctx)).result.current;
    expect(first.prevKey).toBeNull();
    first.goPrev();
    const last = renderHook(() => useTaskContext('T-2', ctx)).result.current;
    expect(last.nextKey).toBeNull();
    last.goNext();
    expect(navigate).not.toHaveBeenCalled();
  });
  it('is hidden without a ctx or when the key is not in the snapshot', () => {
    const none = renderHook(() => useTaskContext('T-1', undefined)).result.current;
    expect(none.position).toBeNull();
    const missing = renderHook(() => useTaskContext('T-9', seed(['T-1']))).result.current;
    expect(missing.position).toBeNull();
    missing.goNext();
    expect(navigate).not.toHaveBeenCalled();
    expect(binding('tasks.page-next').when?.()).toBe(false);
  });
  it('binds J/K and the arrows on the task page scope only', () => {
    const ctx = seed(['T-1', 'T-2', 'T-3']);
    renderHook(() => useTaskContext('T-2', ctx));
    for (const [id, keys] of [
      ['tasks.page-next', 'j'],
      ['tasks.page-previous', 'k'],
      ['tasks.page-down', 'down'],
      ['tasks.page-up', 'up'],
    ] as const) {
      expect(binding(id).scope).toBe('route:tasks.task');
      expect(binding(id).keys).toBe(keys);
      expect(binding(id).when?.()).toBe(true);
    }
    act(() => {
      binding('tasks.page-next').run(new KeyboardEvent('keydown'));
    });
    expect(navigate).toHaveBeenCalledWith(expect.objectContaining({ params: { key: 'T-3' } }));
  });
  it('does not act while a menu or button has focus', () => {
    const ctx = seed(['T-1', 'T-2']);
    renderHook(() => useTaskContext('T-1', ctx));
    const button = document.createElement('button');
    document.body.append(button);
    button.focus();
    expect(binding('tasks.page-next').when?.()).toBe(false);
    button.remove();
  });
});

describe('useOpenTaskInContext', () => {
  const opened = () => {
    const call = navigate.mock.calls.at(-1)?.[0] as { search?: { ctx: string } };
    return call.search?.ctx ?? '';
  };
  const keysOf = (ctx: string) =>
    (
      JSON.parse(sessionStorage.getItem(`wrapt.tasks.context.${ctx}`) ?? '{}') as {
        keys: string[];
      }
    ).keys;

  it('saves the displayed order and navigates with the ctx', () => {
    const { result } = renderHook(() => useOpenTaskInContext(['T-1', 'T-2'], 'list', 'All open'));
    result.current('T-2');
    expect(keysOf(opened())).toEqual(['T-1', 'T-2']);
  });
  it('saves the order shown after another page loaded and after regrouping', () => {
    const { result, rerender } = renderHook(
      ({ keys }) => useOpenTaskInContext(keys, 'list', 'All open'),
      { initialProps: { keys: ['T-1', 'T-2'] } },
    );
    rerender({ keys: ['T-1', 'T-2', 'T-3', 'T-4'] });
    result.current('T-3');
    expect(keysOf(opened())).toEqual(['T-1', 'T-2', 'T-3', 'T-4']);
    rerender({ keys: ['T-4', 'T-1', 'T-3', 'T-2'] });
    result.current('T-1');
    expect(keysOf(opened())).toEqual(['T-4', 'T-1', 'T-3', 'T-2']);
  });
  it('still navigates when storage fails', () => {
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    const { result } = renderHook(() => useOpenTaskInContext(['T-1'], 'board', 'Board'));
    result.current('T-1');
    expect(navigate).toHaveBeenCalledWith({ to: '/tasks/$key', params: { key: 'T-1' } });
  });
});
