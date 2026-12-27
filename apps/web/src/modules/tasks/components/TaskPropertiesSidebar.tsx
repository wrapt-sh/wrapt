import { Button, Icon, PriorityGlyph, cn } from '@wrapt/ui';
import { Calendar, CornerLeftUp, Globe, Lock } from 'lucide-react';
import { Fragment, useId, type ReactNode } from 'react';
import { usePerson } from '@/shell/sdk';
import { isOverdue, shortDate } from '../model/dates';
import type { Person } from '../model/people';
import { priorityLabel } from '../model/priority';
import { statusLabel } from '../model/status';
import type { Task, TaskSummary, TaskType } from '../types';
import { isFullTask } from '../hooks/use-task-panel';
import { TaskAssignee } from './TaskAssignee';
import { TaskLoading } from './TaskLoading';
import { PropertyPopover, type ApplyProperty, type TaskProperty } from './pickers';
import { TaskStatusIcon } from './TaskStatus';
import { TaskTypeName } from './TaskTypeChip';

/**
 * The task's properties as click-to-edit rows: a label, then the value as text (no boxed selects).
 * A row opens TG1's shared picker in a popover (`PropertyPopover`); `openProperty` lets the page's
 * single-key shortcuts open the same popover. An empty value reads as the action.
 * In the rail the rows are a stack; on a narrow window (`grid`) they stand in two columns.
 */
export function TaskPropertiesSidebar({
  task,
  types,
  viewer,
  disabled,
  onApply,
  openProperty,
  onOpenProperty,
  visibilityControl,
  zone = 'UTC',
  grid = false,
}: {
  task: TaskSummary;
  types: readonly TaskType[];
  viewer: Person;
  disabled: boolean;
  onApply: ApplyProperty;
  /** The property whose popover is open, when the host controls it. */
  openProperty?: TaskProperty | undefined;
  onOpenProperty?: ((property: TaskProperty | undefined) => void) | undefined;
  visibilityControl?: ReactNode;
  zone?: string;
  /** A narrow window: two columns of rows, one below 380 px. */
  grid?: boolean;
}) {
  const baseId = useId();
  const full: Task | undefined = isFullTask(task) ? task : undefined;
  const overdue = isOverdue(task.due_date, task.status, new Date(), zone);
  const { person, isLoading, isError } = usePerson(task.assignee_id);
  const assignee = task.assignee_id
    ? task.assignee_id === viewer.id
      ? viewer.name
      : isError
        ? 'Name unavailable'
        : person
          ? person.display_name
          : isLoading
            ? 'Loading name'
            : 'Unknown person'
    : 'No assignee';
  const type = types.find((t) => t.key === task.type);
  const properties: {
    property: TaskProperty;
    label?: string;
    text: string;
    icon?: ReactNode;
    value?: ReactNode;
    hint?: string;
    empty?: boolean;
  }[] = [
    {
      property: 'Status',
      text: statusLabel(task.status),
      icon: <TaskStatusIcon status={task.status} />,
      hint: 'S',
    },
    {
      property: 'Priority',
      text: priorityLabel(task.priority),
      icon: <PriorityGlyph priority={task.priority} label={priorityLabel(task.priority)} />,
      hint: 'P',
      empty: task.priority === 'none',
    },
    {
      property: 'Assignee',
      text: assignee,
      icon: task.assignee_id ? <TaskAssignee assigneeId={task.assignee_id} /> : undefined,
      hint: 'A',
      empty: !task.assignee_id,
    },
    {
      property: 'Type',
      text: type?.label ?? task.type,
      value: <TaskTypeName type={type} label={task.type} />,
      hint: 'T',
    },
    {
      property: 'Tags',
      text: task.labels.map((label) => label.name).join(', ') || 'Add label',
      empty: task.labels.length === 0,
      hint: 'L',
      value: task.labels.length ? (
        <span className="flex flex-wrap gap-1 py-1">
          {task.labels.map((label) => (
            <Fragment key={label.id}>
              {/* Whitespace-only text is not rendered in a flex container; it separates the chips in the accessible name. */}{' '}
              <span className="max-w-full truncate rounded-[5px] border border-line-2 bg-surface px-1.5 text-[11.5px] leading-4.5">
                {label.name}
              </span>
            </Fragment>
          ))}
        </span>
      ) : undefined,
    },
    {
      property: 'Due',
      label: 'Due date',
      text: task.due_date
        ? `${shortDate(task.due_date, zone)}${overdue ? ', overdue' : ''}`
        : 'Add due date',
      icon: task.due_date ? (
        <Icon icon={Calendar} size={14} className={overdue ? 'text-bad-ink' : 'text-fg-3'} />
      ) : undefined,
      empty: !task.due_date,
      hint: 'D',
    },
    {
      property: 'Parent',
      text: task.parent ?? 'Set parent',
      icon: task.parent ? <Icon icon={CornerLeftUp} size={14} className="text-fg-3" /> : undefined,
      empty: !task.parent,
      hint: '⇧P',
    },
  ];
  const rowClass = cn(
    'grid min-h-7 items-start',
    grid
      ? 'grid-cols-[68px_minmax(0,1fr)] @max-[379px]:grid-cols-[88px_minmax(0,1fr)]'
      : 'grid-cols-[88px_minmax(0,1fr)]',
  );
  // A finger needs 40 px (PRD-00, WCAG 2.5.8): every row of the rail is that tall on a phone.
  const labelClass = 'truncate pr-2 text-[12.5px] leading-7 text-fg-3 max-md:leading-10';
  const valueClass =
    'group relative -ml-1.5 flex min-h-7 min-w-0 items-center max-md:min-h-10 gap-1.75 rounded-md px-1.5 hover:bg-hover focus-within:bg-hover';
  return (
    <dl
      aria-label="Task properties"
      className={cn(
        'text-md',
        grid ? 'grid grid-cols-2 gap-x-4 @max-[379px]:grid-cols-1' : 'flex flex-col gap-px',
      )}
    >
      {properties.map(({ property, label, text, icon, value, hint, empty }) => (
        <div key={property} className={rowClass}>
          <dt className={labelClass}>{label ?? property}</dt>
          <dd className={valueClass}>
            {/* The name prefix lives outside the button, so the button's own text is only the visible value. */}
            <span id={`${baseId}-${property}-prefix`} hidden>
              Set {property.toLowerCase()}:
            </span>
            {icon && (
              <span className="flex size-4 shrink-0 items-center justify-center">{icon}</span>
            )}
            <PropertyPopover
              property={property}
              task={task}
              viewer={viewer}
              onApply={onApply}
              side="left"
              align="start"
              {...(onOpenProperty
                ? {
                    open: openProperty === property,
                    onOpenChange: (open: boolean) => {
                      onOpenProperty(open ? property : undefined);
                    },
                  }
                : {})}
            >
              <Button
                size="sm"
                variant="ghost"
                className={cn(
                  'h-auto min-h-6 min-w-0 flex-1 justify-start px-0 text-left text-md font-normal whitespace-normal text-fg after:absolute after:inset-0 hover:bg-transparent max-md:h-auto',
                  property === 'Due' && overdue ? 'text-bad-ink' : empty && 'text-fg-3',
                )}
                disabled={disabled}
                aria-labelledby={`${baseId}-${property}-prefix ${baseId}-${property}-value`}
              >
                <span id={`${baseId}-${property}-value`} className="min-w-0">
                  {value ?? text}
                </span>
              </Button>
            </PropertyPopover>
            {hint && (
              <kbd
                aria-hidden="true"
                className="pointer-events-none relative hidden font-sans text-2xs text-fg-3 group-focus-within:inline group-hover:inline"
              >
                {hint}
              </kbd>
            )}
          </dd>
        </div>
      ))}
      <div className={rowClass}>
        <dt className={labelClass}>Visibility</dt>
        <dd className={cn(valueClass, '[&_button]:px-0 [&_button]:text-md [&_button]:font-normal')}>
          <span className="flex size-4 shrink-0 items-center justify-center">
            <Icon
              icon={full?.visibility === 'restricted' ? Lock : Globe}
              size={14}
              className="text-fg-3"
            />
          </span>
          {visibilityControl ??
            (full ? (
              full.visibility === 'restricted' ? (
                'Restricted'
              ) : (
                'Org'
              )
            ) : (
              <TaskLoading label="Loading visibility" className="h-5 w-24" />
            ))}
        </dd>
      </div>
    </dl>
  );
}
