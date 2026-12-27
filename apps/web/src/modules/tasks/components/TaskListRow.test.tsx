import { act, render, screen } from '@testing-library/react';
import { useCallback, useEffect, useState } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { TaskSummary } from '../types';
import { TaskListRow } from './TaskListRow';
import { storyClock, storyRows, storyTypes, storyViewer } from './story-data';

const renders = vi.hoisted(() => ({ keys: [] as string[] }));

vi.mock('./TaskRow', () => ({
  TaskRow: ({ task }: { task: TaskSummary }) => {
    renders.keys.push(task.key);
    return <span>{task.key}</span>;
  },
  taskRowMenuKey: () => undefined,
}));

const template = storyRows[0];
if (!template) throw new Error('Missing story row');
const tasks: TaskSummary[] = Array.from({ length: 500 }, (_, n) => ({
  ...template,
  id: `task-${String(n)}`,
  key: `T-${String(n + 1)}`,
}));
let setActive: (id: string) => void = () => undefined;

/** The list's own wiring: stable props for every row, a boolean per row for the active one. */
function Rows() {
  const [activeRowId, setId] = useState('todo:T-1');
  const [focus, setFocus] = useState(false);
  useEffect(() => {
    setActive = setId;
  }, []);
  const activate = useCallback((_key: string, rowId: string) => {
    setId(rowId);
  }, []);
  return (
    <div
      role="grid"
      onFocusCapture={() => {
        setFocus(true);
      }}
    >
      {tasks.map((task, index) => {
        const id = `todo:${task.key}`;
        const active = id === activeRowId;
        return (
          <TaskListRow
            key={id}
            {...storyClock}
            viewer={storyViewer}
            types={storyTypes}
            id={id}
            at={index + 1}
            kind="task"
            task={task}
            rows={tasks}
            active={active}
            focused={focus && active}
            tabbable={active}
            onActivate={activate}
          />
        );
      })}
    </div>
  );
}

describe('TaskListRow (PF-31)', () => {
  beforeEach(() => {
    renders.keys = [];
  });

  it('changing the active row re-renders at most two of 500 rows', () => {
    render(<Rows />);
    expect(renders.keys).toHaveLength(500);
    expect(screen.getAllByRole('row')).toHaveLength(500);
    renders.keys = [];
    act(() => {
      setActive('todo:T-7');
    });
    expect(renders.keys.length).toBeLessThanOrEqual(2);
    expect(renders.keys).toEqual(expect.arrayContaining(['T-1', 'T-7']));
    expect(document.getElementById('task-list-todo:T-7')).toHaveAttribute('tabindex', '0');
    expect(document.getElementById('task-list-todo:T-1')).toHaveAttribute('tabindex', '-1');
  });

  it('keeps the grid row markup of a task row', () => {
    render(<Rows />);
    const row = document.getElementById('task-list-todo:T-3');
    expect(row).toHaveAttribute('role', 'row');
    expect(row).toHaveAttribute('aria-rowindex', '3');
    expect(row).toHaveAttribute('aria-selected', 'false');
  });
});
