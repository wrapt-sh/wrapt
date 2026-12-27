import { act, render, renderHook } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { storyRows } from '../components/story-data';
import { useTaskNavigation } from './use-task-navigation';

const peek: { ref: string | undefined } = vi.hoisted(() => ({ ref: undefined }));
vi.mock('@/shell/sdk', () => ({
  usePeek: () => peek,
  useShortcut: () => undefined,
  useShortcutScope: () => undefined,
}));
afterEach(() => {
  peek.ref = undefined;
  vi.restoreAllMocks();
});
describe('occurrence navigation', () => {
  it.each(['board', 'list'] as const)(
    'restores %s focus by task key when its occurrence is replaced before the focus frame',
    (layout) => {
      render(
        <section id={`task-${layout}`}>
          <div id={`task-${layout}-todo:T-2`} role="row" tabIndex={0}>
            <div data-task-key="T-2" />
          </div>
        </section>,
      );
      const { result, rerender } = renderHook(() =>
        useTaskNavigation(storyRows, layout, false, undefined, undefined, ['todo:T-1', 'todo:T-2']),
      );
      act(() => {
        result.current.activate('T-2', 'todo:T-2');
      });
      peek.ref = 'T-2';
      rerender();
      const frames: FrameRequestCallback[] = [];
      vi.spyOn(window, 'requestAnimationFrame').mockImplementation((callback) =>
        frames.push(callback),
      );
      peek.ref = undefined;
      rerender();
      const moved = document.createElement('div');
      moved.id = `task-${layout}-in_progress:T-2`;
      if (layout === 'list') {
        moved.setAttribute('role', 'row');
        const task = document.createElement('div');
        task.dataset.taskKey = 'T-2';
        moved.append(task);
      } else moved.dataset.taskKey = 'T-2';
      moved.tabIndex = 0;
      document.getElementById(`task-${layout}-todo:T-2`)?.replaceWith(moved);
      act(() => {
        for (const callback of frames) callback(0);
      });
      expect(moved).toHaveFocus();
    },
  );

  it('retains task selection after its group changes', () => {
    const { result, rerender } = renderHook(
      ({ ids }) => useTaskNavigation(storyRows, 'list', false, undefined, undefined, ids),
      {
        initialProps: { ids: ['todo:T-1', 'todo:T-2'] },
      },
    );
    act(() => {
      result.current.activate('T-2', 'todo:T-2');
    });
    expect(result.current.activeKey).toBe('T-2');
    rerender({ ids: ['todo:T-1', 'in_progress:T-2'] });
    expect(result.current.activeKey).toBe('T-2');
    expect(result.current.activeRowId).toBe('in_progress:T-2');
  });
});
