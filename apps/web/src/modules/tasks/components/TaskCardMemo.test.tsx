import { render } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { TaskNavigation } from '../hooks/use-task-navigation';
import type { TaskSummary } from '../types';
import { TaskCard } from './TaskCard';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';
import { TaskPeopleProvider } from './story-people';

const renders = vi.hoisted(() => ({ keys: [] as string[] }));

// The lock is drawn by every card render, so its calls count card renders.
vi.mock('./TaskLock', () => ({
  TaskLock: ({ visibility }: { visibility: string }) => {
    renders.keys.push(visibility);
    return null;
  },
}));

const template = storyRows[0];
if (!template) throw new Error('Missing story row');
const tasks: TaskSummary[] = Array.from({ length: 300 }, (_, n) => ({
  ...template,
  id: `task-${String(n)}`,
  key: `T-${String(n + 1)}`,
  visibility: n === 0 ? 'restricted' : 'org',
}));

const navigation = (activeKey: string): TaskNavigation => ({
  activeKey,
  activeRowId: `todo:${activeKey}`,
  id: (key) => `task-board-todo:${key}`,
  focusActive: () => undefined,
  activate: () => undefined,
});

function Cards({ activeKey }: { activeKey: string }) {
  // A new navigation object per render, like the board's.
  const nav = navigation(activeKey);
  return (
    <>
      {tasks.map((task) => (
        <TaskCard
          key={task.key}
          task={task}
          viewer={storyViewer}
          types={storyTypes}
          {...storyClock}
          navigation={nav}
        />
      ))}
    </>
  );
}

describe('TaskCard (PF-31)', () => {
  beforeEach(() => {
    renders.keys = [];
  });

  it('re-renders only the two cards whose active flag changes', () => {
    const { rerender, container } = render(<Cards activeKey="T-1" />, {
      wrapper: TaskPeopleProvider,
    });
    expect(renders.keys).toHaveLength(300);
    renders.keys = [];
    rerender(<Cards activeKey="T-2" />);
    expect(renders.keys.length).toBeLessThanOrEqual(2);
    expect(container.querySelector('[data-task-key="T-2"]')).toHaveAttribute('data-active', 'true');
    expect(container.querySelector('[data-task-key="T-1"]')).toHaveAttribute(
      'data-active',
      'false',
    );
  });

  it('re-renders a card whose task changes', () => {
    const { rerender } = render(<Cards activeKey="T-1" />, { wrapper: TaskPeopleProvider });
    renders.keys = [];
    const first = tasks[5];
    if (!first) throw new Error('Missing task');
    tasks[5] = { ...first, title: 'Renamed' };
    rerender(<Cards activeKey="T-1" />);
    expect(renders.keys).toHaveLength(1);
  });
});
