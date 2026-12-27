import { Icon, PriorityGlyph } from '@wrapt/ui';
import { Calendar, Lock } from 'lucide-react';
import { usePeopleLookup } from '@/shell/sdk';
import { dueLabel, isOverdue } from '../model/dates';
import { personLabel, type Person } from '../model/people';
import { priorityLabel } from '../model/priority';
import { statusLabel } from '../model/status';
import type { Task, TaskSummary } from '../types';
import { TaskStatusIcon } from './TaskStatus';

export function TaskHoverCardView({
  task,
  viewer,
  now,
  zone,
}: {
  task: TaskSummary & Partial<Pick<Task, 'visibility'>>;
  viewer: Person;
  now: Date;
  zone: string;
}) {
  const { people } = usePeopleLookup([task.assignee_id]);
  return (
    <article aria-label={`Task ${task.key}`} className="max-w-80 space-y-3 text-fg">
      <div className="flex items-center gap-2 text-sm text-fg-2">
        <span className="font-mono">{task.key}</span>
        {task.visibility === 'restricted' && <Icon icon={Lock} size={12} label="Restricted" />}
      </div>
      <p className="text-md font-medium">{task.title}</p>
      <dl className="grid grid-cols-[auto_1fr] items-center gap-x-4 gap-y-2 text-sm">
        <dt className="text-fg-2">Status</dt>
        <dd className="flex items-center gap-1.5">
          <TaskStatusIcon status={task.status} />
          {statusLabel(task.status)}
        </dd>
        <dt className="text-fg-2">Priority</dt>
        <dd className="flex items-center gap-1.5">
          <PriorityGlyph priority={task.priority} label={priorityLabel(task.priority)} />
          {priorityLabel(task.priority)}
        </dd>
        <dt className="text-fg-2">Assignee</dt>
        <dd>{personLabel(task.assignee_id, viewer, people)}</dd>
        <dt className="text-fg-2">Due</dt>
        <dd
          className={
            isOverdue(task.due_date, task.status, now, zone)
              ? 'flex items-center gap-1.5 text-bad-ink'
              : 'flex items-center gap-1.5'
          }
        >
          <Icon icon={Calendar} size={12} />
          {task.due_date ? (
            <time dateTime={task.due_date}>{dueLabel(task.due_date, now, zone)}</time>
          ) : (
            'No due date'
          )}
        </dd>
      </dl>
    </article>
  );
}
