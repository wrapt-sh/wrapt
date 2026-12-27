import { cn, Icon, Pill, PriorityGlyph } from '@wrapt/ui';
import { Link } from '@tanstack/react-router';
import { Ban, CalendarDays, GitBranch, ListTree } from 'lucide-react';
import { memo } from 'react';
import { shortDate, isOverdue } from '../model/dates';
import type { Person } from '../model/people';
import { TaskExtraChips } from './TaskExtras';
import { priorityLabel } from '../model/priority';
import { typeColor } from '../model/type-color';
import type { TaskSummary, TaskType } from '../types';
import { PROPERTIES } from '../hooks/task-search';
import type { TaskNavigation } from '../hooks/use-task-navigation';
import { TaskAssignee } from './TaskAssignee';
import { TaskLock } from './TaskLock';

export interface TaskAppearance {
  viewer: Person;
  types: readonly TaskType[];
  now: Date;
  zone: string;
  properties?: readonly string[];
  onOpen?: ((task: TaskSummary) => void) | undefined;
  managedFocus?: boolean | undefined;
}
export const TASK_PROP =
  'inline-flex h-5 min-w-5 items-center justify-center gap-1 rounded-[5px] px-1 text-xs whitespace-nowrap text-fg-2 inset-ring-1 inset-ring-line-2';

export function TaskTypeChip({ typeKey, types }: { typeKey: string; types: readonly TaskType[] }) {
  const type = types.find((item) => item.key === typeKey);
  return (
    <span className="inline-flex h-5 shrink-0 items-center gap-1.25 rounded-full pr-2 pl-1.5 text-xs font-medium whitespace-nowrap text-fg-2 inset-ring-1 inset-ring-line-2">
      <span
        aria-hidden="true"
        className="size-1.75 shrink-0 rounded-full"
        style={{ backgroundColor: typeColor(type ?? { key: typeKey, color: '' }) }}
      />
      {type?.label ?? typeKey}
    </span>
  );
}
export function TaskParentChip({ parent }: { parent: TaskSummary['parent'] }) {
  return parent ? (
    <span className={TASK_PROP} aria-label={`Parent ${parent}`}>
      <Icon icon={GitBranch} size={12} />
      {parent}
    </span>
  ) : null;
}
export function TaskDue({ task, now, zone }: { task: TaskSummary; now: Date; zone: string }) {
  if (!task.due_date) return null;
  const overdue = isOverdue(task.due_date, task.status, now, zone);
  const date = shortDate(task.due_date, zone);
  return (
    <time
      dateTime={task.due_date}
      title={overdue ? 'Overdue' : 'Due'}
      aria-label={`${overdue ? 'Overdue' : 'Due'}: ${date}`}
      className={cn(TASK_PROP, overdue && 'text-bad-ink')}
    >
      <Icon icon={CalendarDays} size={12} />
      {date}
    </time>
  );
}
export function TaskTitle({
  task,
  onOpen,
  managedFocus,
  stretch,
}: {
  task: TaskSummary;
  onOpen?: ((task: TaskSummary) => void) | undefined;
  managedFocus?: boolean | undefined;
  stretch?: boolean;
}) {
  return (
    <Link
      to="/tasks/$key"
      params={{ key: task.key }}
      tabIndex={managedFocus ? -1 : undefined}
      className={cn(
        'min-w-0 cursor-default font-medium text-fg outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent',
        stretch && 'after:absolute after:inset-0',
      )}
      onClick={(event) => {
        if (
          onOpen &&
          event.button === 0 &&
          !event.metaKey &&
          !event.ctrlKey &&
          !event.altKey &&
          !event.shiftKey
        ) {
          event.preventDefault();
          event.stopPropagation();
          onOpen(task);
        }
      }}
    >
      {task.title}
    </Link>
  );
}
type TaskCardProps = TaskAppearance & {
  task: TaskSummary;
  navigation?: TaskNavigation | undefined;
};

/**
 * The navigation object is new on every render of the board, so it is compared by what this card
 * reads from it: whether it is the active card and its element id. Moving the active card then
 * re-renders two cards, not the whole board. A skipped card keeps an older `activate`, which is
 * safe: the row id it resolves for its own key does not change while its task is the same.
 */
function sameCard(a: TaskCardProps, b: TaskCardProps): boolean {
  const key = a.task.key;
  if (a.task !== b.task) return false;
  for (const name of Object.keys({ ...a, ...b }) as (keyof TaskCardProps)[]) {
    if (name !== 'navigation' && a[name] !== b[name]) return false;
  }
  const x = a.navigation;
  const y = b.navigation;
  if (!x || !y) return x === y;
  return (x.activeKey === key) === (y.activeKey === key) && x.id(key) === y.id(key);
}

export const TaskCard = memo(function TaskCard({
  task,
  types,
  now,
  zone,
  properties = PROPERTIES,
  onOpen,
  navigation,
}: TaskCardProps) {
  return (
    <div
      className="relative -mx-3 -my-2.5 flex cursor-default flex-col gap-2 px-3 py-2.5 text-base outline-offset-4 focus-visible:outline-2 focus-visible:outline-accent"
      id={navigation?.id(task.key)}
      tabIndex={navigation ? (navigation.activeKey === task.key ? 0 : -1) : undefined}
      role="group"
      aria-label={`${task.key} ${task.title}`}
      data-active={navigation ? navigation.activeKey === task.key : undefined}
      onFocus={() => navigation?.activate(task.key)}
      data-task-key={task.key}
      data-task-rank={task.rank}
    >
      <div className="flex items-center gap-2">
        <span className="inline-flex items-center gap-1 text-sm font-medium text-fg-3 tabular-nums">
          {task.key}
          <TaskLock visibility={task.visibility} />
        </span>
        {task.status === 'suggested' && <Pill>Suggested</Pill>}
        <span className="flex-1" />
        {properties.includes('assignee') && <TaskAssignee assigneeId={task.assignee_id} />}
      </div>
      <span className="font-medium leading-[1.4]">
        <TaskTitle task={task} onOpen={onOpen} managedFocus={Boolean(navigation)} stretch />
      </span>
      <div className="flex flex-wrap items-center gap-1.5 text-xs text-fg-3">
        {properties.includes('priority') && (
          <span className={TASK_PROP}>
            <PriorityGlyph priority={task.priority} label={priorityLabel(task.priority)} />
          </span>
        )}
        {properties.includes('type') && <TaskTypeChip typeKey={task.type} types={types} />}
        <TaskParentChip parent={task.parent} />
        {task.type === 'ab' && (
          <TaskExtraChips taskKey={task.key} taskType={task.type} taskTitle={task.title} />
        )}
        {properties.includes('due') && <TaskDue task={task} now={now} zone={zone} />}
        <span className="ml-auto inline-flex items-center gap-1.5">
          {task.blocked && (
            <span role="img" aria-label="Blocked" title="Blocked">
              <Icon icon={Ban} size={12} />
            </span>
          )}
          {task.children.total > 0 && (
            <span
              className="inline-flex items-center gap-0.75"
              aria-label={`${String(task.children.done)} of ${String(task.children.total)} sub-tasks done`}
            >
              <Icon icon={ListTree} size={12} />
              {task.children.done}/{task.children.total}
            </span>
          )}
        </span>
        {properties.includes('labels') &&
          task.labels.map((label) => (
            <span className={TASK_PROP} key={label.id}>
              {label.name}
            </span>
          ))}
      </div>
    </div>
  );
}, sameCard);
