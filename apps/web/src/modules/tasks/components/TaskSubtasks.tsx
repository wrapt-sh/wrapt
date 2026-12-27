import { Button, Icon } from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { Plus } from 'lucide-react';
import { useState, type ReactNode } from 'react';
import { EntityLink, useWriteState } from '@/shell/sdk';
import { subtasksQuery } from '../api';
import { useTaskPatch } from '../hooks/use-task-patch';
import type { ChildCounts, TaskSummary } from '../types';
import { MoreButton } from './MoreButton';
import { TaskAssignee } from './TaskAssignee';
import { TaskLoading } from './TaskLoading';
import { TaskPickerDialog } from './TaskPickerDialog';
import { TaskStatusIcon } from './TaskStatus';

/** The rows a closed list shows; a list with one more than this shows all of them. */
const SHOWN = 4;
const finished = (task: TaskSummary) => task.status === 'done' || task.status === 'canceled';

export function TaskSubtasks({ task }: { task: TaskSummary }) {
  const [adding, setAdding] = useState(false);
  const write = useWriteState();
  return (
    <section
      id="sub-tasks"
      aria-labelledby="task-sub-tasks-heading"
      className="flex min-w-0 flex-col gap-1.5"
    >
      <div className="flex min-h-6 items-center gap-2">
        <h3 id="task-sub-tasks-heading" className="text-md font-semibold">
          Sub-tasks
        </h3>
        {task.children.total > 0 && <SubtaskProgress counts={task.children} />}
        <Button
          size="sm"
          variant="ghost"
          className="-mr-2 ml-auto"
          disabled={write.disabled}
          title={write.label ?? undefined}
          onClick={() => {
            setAdding(true);
          }}
        >
          <Icon icon={Plus} size={14} />
          Add sub-tasks
        </Button>
      </div>
      <SubtaskPage taskKey={task.key} total={task.children.total} />
      {adding && (
        <AddSubtaskDialog
          parent={task}
          onClose={() => {
            setAdding(false);
          }}
        />
      )}
    </section>
  );
}

export function SubtaskProgress({ counts }: { counts: ChildCounts }) {
  return (
    <p aria-live="polite" className="text-sm text-fg-3 tabular-nums">
      {counts.done}/{counts.total} done
    </p>
  );
}

export type RenderSubtaskLink = (ref: string, content: ReactNode, className: string) => ReactNode;
const renderSubtaskLink: RenderSubtaskLink = (ref, content, className) => (
  <EntityLink refId={ref} className={className}>
    {content}
  </EntityLink>
);

export function SubtaskRows({
  rows,
  renderLink = renderSubtaskLink,
}: {
  rows: readonly TaskSummary[];
  renderLink?: RenderSubtaskLink;
}) {
  return (
    <ul aria-label="Sub-tasks">
      {rows.map((child) => (
        <li key={child.key} className="border-b border-line">
          {renderLink(
            child.key,
            <>
              <TaskStatusIcon status={child.status} />{' '}
              <span className="min-w-0 flex-1 truncate">{child.title}</span>{' '}
              <TaskAssignee assigneeId={child.assignee_id} />{' '}
              <span className="shrink-0 text-sm text-fg-3 tabular-nums">{child.key}</span>
            </>,
            'flex min-h-8 min-w-0 items-center gap-2.5 text-md text-fg hover:bg-hover hover:no-underline hover:[box-shadow:-6px_0_0_var(--color-hover),6px_0_0_var(--color-hover)] focus-visible:outline-2 focus-visible:outline-accent',
          )}
        </li>
      ))}
    </ul>
  );
}

/**
 * One page of sub-tasks. The first page is cut to a few rows, open ones first, so the activity
 * stays near; "Show n more" shows every page.
 */
function SubtaskPage({
  taskKey,
  total = 0,
  cursor,
  expanded = false,
}: {
  taskKey: string;
  total?: number;
  cursor?: string;
  expanded?: boolean;
}) {
  const query = useQuery(subtasksQuery(taskKey, cursor));
  const [showAll, setShowAll] = useState(expanded);
  const items = query.data?.items ?? [];
  const next = query.data?.next_cursor;
  const cut = !showAll && (items.length > SHOWN + 1 || Boolean(next));
  const rows = cut
    ? [...items.filter((row) => !finished(row)), ...items.filter(finished)].slice(0, SHOWN)
    : items;
  return (
    <>
      {query.isPending && <TaskLoading label="Loading sub-tasks" />}
      {query.error && (
        <p role="alert" className="text-sm text-bad-ink">
          {query.error.message}
          <Button
            size="sm"
            onClick={() => {
              void query.refetch();
            }}
          >
            Retry sub-tasks
          </Button>
        </p>
      )}
      {rows.length > 0 && <SubtaskRows rows={rows} />}
      {cut && (
        <MoreButton
          onClick={() => {
            setShowAll(true);
          }}
        >
          {total > rows.length ? `Show ${String(total - rows.length)} more` : 'Show more'}
        </MoreButton>
      )}
      {showAll && next && <SubtaskPage key={next} taskKey={taskKey} cursor={next} expanded />}
    </>
  );
}

function AddSubtaskDialog({ parent, onClose }: { parent: TaskSummary; onClose: () => void }) {
  const [child, setChild] = useState<TaskSummary>();
  const patch = useTaskPatch(child ?? parent, onClose);
  return (
    <TaskPickerDialog
      title="Add existing sub-task"
      exclude={parent.key}
      selected={child}
      onSelect={setChild}
      onClose={onClose}
      disabled={patch.writeState.disabled || patch.isPending}
    >
      <Button
        variant="primary"
        disabled={!child || patch.isPending}
        onClick={() => {
          if (child) patch.mutate({ parent: parent.key });
        }}
      >
        Add sub-task
      </Button>
      {Object.values(patch.errors).map((error) => (
        <p key={error} role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      ))}
    </TaskPickerDialog>
  );
}
