import { cn } from '@wrapt/ui';
import { memo, type ReactNode } from 'react';
import type { OpenNewTask } from '../hooks/new-task-link';
import type { TaskSummary } from '../types';
import type { TaskAppearance } from './TaskCard';
import { TaskRow, taskRowMenuKey } from './TaskRow';

export interface TaskListRowProps extends TaskAppearance {
  /** The stream row id (`<group>:<task key>`, `header:<group>`, `footer:<group>`). */
  id: string;
  /** The 1-based `aria-rowindex`. */
  at: number;
  kind: 'task' | 'header' | 'footer';
  /** A header or footer row's content; a task row renders its own. */
  children?: ReactNode;
  task?: TaskSummary | undefined;
  before?: TaskSummary | undefined;
  after?: TaskSummary | undefined;
  previous?: TaskSummary | undefined;
  next?: TaskSummary | undefined;
  rows?: readonly TaskSummary[] | undefined;
  manual?: boolean;
  onNewTask?: OpenNewTask | undefined;
  /** Stable: opens the task's full page. */
  openFullPage?: ((key: string) => void) | undefined;
  /**
   * Whether this row is the active one, decided by the list for this row alone. A list passes a
   * boolean, not the active id, so moving the active row re-renders the two rows that change.
   */
  active?: boolean;
  /** Active and the list holds focus. */
  focused?: boolean;
  /** The row is the page's tab stop (not virtualised and active). */
  tabbable?: boolean;
  /** Stable: the same function for every row. */
  onActivate: (key: string, rowId: string) => void;
}

/** One row of the task list: the grid row wrapper and, for a task, its row. Memoised. */
export const TaskListRow = memo(function TaskListRow({
  id,
  at,
  kind,
  children,
  task,
  active = false,
  focused = false,
  tabbable = false,
  onActivate,
  ...rest
}: TaskListRowProps) {
  const {
    before,
    after,
    previous,
    next,
    rows,
    manual = false,
    onNewTask,
    openFullPage,
    ...appearance
  } = rest;
  return (
    <div
      id={`task-list-${id}`}
      role="row"
      aria-rowindex={at}
      aria-selected={kind === 'task' ? focused : undefined}
      tabIndex={tabbable ? 0 : -1}
      className={cn(
        'group/task-list-row outline-offset-[-2px] focus-visible:outline-2 focus-visible:outline-accent',
        kind === 'header' && 'sticky top-0 z-10',
      )}
      onKeyDown={kind === 'task' ? taskRowMenuKey : undefined}
      onFocus={() => {
        if (kind === 'task' && task) onActivate(task.key, id);
      }}
    >
      <div role="gridcell">
        {kind === 'task' ? (
          task ? (
            <TaskRow
              {...appearance}
              task={task}
              managedFocus
              active={active}
              highlighted={focused}
              manual={manual}
              rows={rows}
              onNewTask={onNewTask}
              openFullPage={openFullPage}
              before={before}
              after={after}
              previous={previous}
              next={next}
            />
          ) : null
        ) : (
          children
        )}
      </div>
    </div>
  );
});
