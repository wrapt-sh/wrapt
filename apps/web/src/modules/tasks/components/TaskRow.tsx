import { cn, Icon, Pill, PriorityGlyph, virtualAnchor, type VirtualAnchor } from '@wrapt/ui';
import { Ban, MoreHorizontal } from 'lucide-react';
import { useState, type KeyboardEvent } from 'react';
import { usePhoneLayout, useWriteState } from '@/shell/sdk';
import { priorityLabel } from '../model/priority';
import { shortDate, isOverdue } from '../model/dates';
import { PROPERTIES } from '../hooks/task-search';
import type { OpenNewTask } from '../hooks/new-task-link';
import { useTaskMove } from '../hooks/use-task-move';
import type { TaskSummary } from '../types';
import {
  TASK_PROP,
  TaskParentChip,
  TaskTypeChip,
  TaskTitle,
  type TaskAppearance,
} from './TaskCard';
import { TaskAssignee } from './TaskAssignee';
import { TaskExtraChips } from './TaskExtras';
import { TaskContextMenu } from './TaskContextMenu';
import { TaskStatusIcon } from './TaskStatus';
import { TaskLock } from './TaskLock';

export interface TaskRowProps extends TaskAppearance {
  task: TaskSummary;
  manual: boolean;
  before?: TaskSummary | undefined;
  after?: TaskSummary | undefined;
  next?: TaskSummary | undefined;
  previous?: TaskSummary | undefined;
  active?: boolean | undefined;
  highlighted?: boolean | undefined;
  /** The loaded rows, so the assignee list shows known names at once. */
  rows?: readonly TaskSummary[] | undefined;
  onNewTask?: OpenNewTask | undefined;
  /** Opens the full page with the list context (`?ctx=`), for the menu's "Open full page". */
  openFullPage?: ((key: string) => void) | undefined;
}

const noNewTask: OpenNewTask = () => undefined;

/**
 * ContextMenu and Shift+F10 on a focused row (or anything inside it) open the row's menu at the
 * row, by sending the row the same `contextmenu` event a right-click would.
 */
export function taskRowMenuKey(event: KeyboardEvent<HTMLElement>) {
  if (
    event.defaultPrevented ||
    !(event.key === 'ContextMenu' || (event.key === 'F10' && event.shiftKey)) ||
    // The menu and its dialogs are portalled, but their key events still bubble here.
    !event.currentTarget.contains(event.target as Node)
  )
    return;
  const host = event.currentTarget;
  const row = host.matches('[data-task-key]')
    ? host
    : host.querySelector<HTMLElement>('[data-task-key]');
  if (!row) return;
  event.preventDefault();
  event.stopPropagation();
  const rect = row.getBoundingClientRect();
  row.dispatchEvent(
    new MouseEvent('contextmenu', {
      bubbles: true,
      cancelable: true,
      clientX: rect.left,
      clientY: rect.bottom,
    }),
  );
}

export function TaskRow(props: TaskRowProps) {
  const { move } = useTaskMove(props.task);
  return <TaskRowView {...props} onMove={move} />;
}

function TaskRowDate({ task, now, zone }: { task: TaskSummary; now: Date; zone: string }) {
  const due = task.status !== 'done' && task.status !== 'canceled' ? task.due_date : null;
  // TaskSummary currently omits created_at. Never substitute updated_at or fetch an entity per row.
  const created =
    'created_at' in task && typeof task.created_at === 'string' ? task.created_at : undefined;
  const value = due ?? created;
  if (!value) return <span className="w-11 shrink-0" />;
  const overdue = Boolean(due && isOverdue(due, task.status, now, zone));
  const label = due ? (overdue ? 'Overdue' : 'Due') : 'Created';
  const date = shortDate(value, zone);
  return (
    <time
      dateTime={value}
      title={label}
      aria-label={`${label}: ${date}`}
      className={cn(
        'w-11 shrink-0 text-right tabular-nums',
        overdue &&
          'text-bad-ink group-data-[highlighted=true]/task-row:bg-surface group-hover/task-row:bg-surface',
      )}
    >
      {date}
    </time>
  );
}

export function TaskRowView({
  task,
  types,
  now,
  zone,
  properties = PROPERTIES,
  onOpen,
  manual,
  before,
  after,
  next,
  previous,
  active,
  highlighted = active,
  managedFocus,
  onMove,
  viewer,
  rows,
  onNewTask = noNewTask,
  openFullPage,
}: TaskRowProps & { onMove: ReturnType<typeof useTaskMove>['move'] }) {
  const state = useWriteState();
  const phone = usePhoneLayout();
  const [open, setOpen] = useState(false);
  const [anchor, setAnchor] = useState<VirtualAnchor>();
  return (
    <div
      className="group/task-row relative flex h-10 min-w-0 max-md:h-12 max-md:pr-1 max-md:pl-3 cursor-default items-center gap-2.5 border-b border-line px-6 text-base hover:bg-hover data-[highlighted=true]:bg-selected"
      data-active={active}
      data-highlighted={highlighted}
      data-task-key={task.key}
      data-task-rank={task.rank}
      tabIndex={managedFocus ? undefined : 0}
      onContextMenu={(event) => {
        if (
          state.disabled ||
          // The menu and its dialogs are portalled, but their events still bubble here.
          !event.currentTarget.contains(event.target as Node) ||
          (event.target instanceof Element && event.target.closest('[role="menu"]'))
        )
          return;
        event.preventDefault();
        setAnchor(virtualAnchor(event.clientX, event.clientY));
        setOpen(true);
      }}
      onKeyDownCapture={taskRowMenuKey}
    >
      {properties.includes('priority') && (
        <PriorityGlyph priority={task.priority} label={priorityLabel(task.priority)} />
      )}
      <span className="inline-flex w-16 shrink-0 items-center gap-1 text-sm font-medium text-fg-3 tabular-nums group-data-[highlighted=true]/task-row:text-fg-2 group-hover/task-row:text-fg-2">
        {task.key}
        <TaskLock visibility={task.visibility} />
      </span>
      <TaskStatusIcon status={task.status} />
      <span className="min-w-0 flex-1 truncate font-medium">
        <TaskTitle task={task} onOpen={onOpen} managedFocus={managedFocus} stretch />
      </span>
      {task.status === 'suggested' && <Pill>Suggested</Pill>}
      <span className="ml-auto flex shrink-0 items-center gap-2 text-sm max-md:[&>:not(:last-child)]:hidden text-fg-3 group-data-[highlighted=true]/task-row:text-fg-2 group-hover/task-row:text-fg-2">
        {task.blocked && (
          <span role="img" aria-label="Blocked" title="Blocked">
            <Icon icon={Ban} size={12} />
          </span>
        )}
        {properties.includes('labels') &&
          task.labels.map((label) => (
            <span className={TASK_PROP} key={label.id}>
              {label.name}
            </span>
          ))}
        <TaskParentChip parent={task.parent} />
        {task.type === 'ab' && (
          <TaskExtraChips taskKey={task.key} taskType={task.type} taskTitle={task.title} />
        )}
        {properties.includes('type') && <TaskTypeChip typeKey={task.type} types={types} />}
        {properties.includes('due') && <TaskRowDate task={task} now={now} zone={zone} />}
        {properties.includes('assignee') && <TaskAssignee assigneeId={task.assignee_id} />}
      </span>
      {phone && (
        <button
          type="button"
          data-slot="row-more"
          disabled={state.disabled}
          aria-label={`More actions for ${task.key}`}
          aria-haspopup="menu"
          aria-expanded={open}
          className="relative z-10 inline-grid size-11 shrink-0 place-items-center rounded-md text-fg-3 outline-offset-2 active:bg-hover focus-visible:outline-2 focus-visible:outline-accent"
          onClick={(event) => {
            event.stopPropagation();
            const rect = event.currentTarget.getBoundingClientRect();
            setAnchor(virtualAnchor(rect.left, rect.bottom));
            setOpen(true);
          }}
        >
          <Icon icon={MoreHorizontal} size={18} />
        </button>
      )}
      <TaskContextMenu
        task={task}
        menu={{ open, onOpenChange: setOpen, anchor }}
        viewer={viewer}
        rows={rows}
        onOpen={onOpen}
        openFullPage={openFullPage}
        onNewTask={onNewTask}
        manual={manual}
        order={{
          canMoveUp: Boolean(before),
          canMoveDown: Boolean(after),
          onMoveUp: () => {
            onMove(task.status, previous, before, true);
          },
          onMoveDown: () => {
            onMove(task.status, after, next, true);
          },
        }}
      />
    </div>
  );
}
