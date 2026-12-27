import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { useShortcutScope, useWriteState, type PatchFields } from '@/shell/sdk';
import { labelsQuery, taskQuery, typesQuery } from '../api';
import { isFullTask } from '../hooks/use-task-panel';
import type { Person } from '../model/people';
import { PRIORITIES, priorityLabel } from '../model/priority';
import { cancelReasonLabel, STATUSES, statusLabel } from '../model/status';
import type { Task, TaskPatch, TaskSummary } from '../types';
import { AssigneePicker } from './AssigneePicker';
import { ParentTaskPicker } from './ParentTaskPicker';
import { TagCombobox } from './TagCombobox';
import { TaskShortcut } from './TaskShortcut';
import { TaskLoading } from './TaskLoading';
import { taskCancellationReasons } from './task-cancellation';

export type TaskProperty = 'Status' | 'Priority' | 'Assignee' | 'Type' | 'Tags' | 'Due' | 'Parent';

export function TaskPropertyPicker({
  property,
  task,
  viewer,
  rows,
  onApply,
  onClose,
  returnFocus,
  assigneeNames = false,
}: {
  property: TaskProperty;
  task: TaskSummary;
  viewer: Person;
  rows: readonly TaskSummary[];
  onApply: (fields: PatchFields<Task>, body?: TaskPatch) => void;
  onClose: () => void;
  returnFocus: () => HTMLElement | null;
  assigneeNames?: boolean;
}) {
  useShortcutScope('overlay:tasks-picker');
  const write = useWriteState();
  const labels = useQuery({ ...labelsQuery(), enabled: property === 'Tags' });
  const types = useQuery({ ...typesQuery(), enabled: property === 'Type' });
  const [canceling, setCanceling] = useState(false);
  const entity = useQuery({
    ...taskQuery(task.key),
    enabled: property === 'Status' && canceling && !isFullTask(task),
  });
  const cancellationTask = isFullTask(task) ? task : entity.data;
  const [names, setNames] = useState(task.labels.map((l) => l.name));
  const [due, setDue] = useState(task.due_date ?? '');
  const [baseDue, setBaseDue] = useState(task.due_date);
  const [baseLabels, setBaseLabels] = useState(task.labels.map((l) => l.name));
  const id = useId();
  const apply = (fields: PatchFields<Task>, body?: TaskPatch) => {
    if (write.disabled) return;
    onApply(fields, body);
    onClose();
  };
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <TaskShortcut
        id="picker-close"
        keys="esc"
        label="Close task picker"
        scope="overlay:tasks-picker"
        run={onClose}
      />
      <DialogContent finalFocus={returnFocus}>
        <DialogHeader>
          <DialogTitle>
            {property} for {task.key}
          </DialogTitle>
        </DialogHeader>
        <DialogBody>
          <fieldset
            disabled={write.disabled}
            title={write.label ?? undefined}
            className="space-y-3"
          >
            <legend className="sr-only">Choose {property.toLowerCase()}</legend>
            {property === 'Status' && (
              <div className="flex flex-col gap-1">
                {task.status === 'suggested' ? (
                  <p className="text-sm text-fg-2">
                    Accept or dismiss this task from its suggestion panel.
                  </p>
                ) : canceling ? (
                  <>
                    <p className="text-sm text-fg-2">Why was this task canceled?</p>
                    {!cancellationTask && <TaskLoading label="Loading cancellation reasons" />}
                    {cancellationTask &&
                      taskCancellationReasons(cancellationTask).map((reason) => (
                        <Button
                          key={reason}
                          variant="ghost"
                          onClick={() => {
                            apply({ status: 'canceled', cancel_reason: reason });
                          }}
                        >
                          {cancelReasonLabel(reason)}
                        </Button>
                      ))}
                  </>
                ) : (
                  STATUSES.filter((s) => s !== 'suggested').map((status) => (
                    <Button
                      key={status}
                      variant={task.status === status ? 'default' : 'ghost'}
                      aria-pressed={task.status === status}
                      onClick={() => {
                        if (status === 'canceled') setCanceling(true);
                        else apply({ status, cancel_reason: null });
                      }}
                    >
                      {statusLabel(status)}
                    </Button>
                  ))
                )}
              </div>
            )}
            {property === 'Priority' && (
              <div className="flex flex-col gap-1">
                {PRIORITIES.map((priority) => (
                  <Button
                    key={priority}
                    variant="ghost"
                    aria-pressed={task.priority === priority}
                    onClick={() => {
                      apply({ priority });
                    }}
                  >
                    {priorityLabel(priority)}
                  </Button>
                ))}
              </div>
            )}
            {property === 'Assignee' && (
              <AssigneePicker
                namesOnly={assigneeNames}
                value={task.assignee_id ?? null}
                onChange={(userId) => {
                  apply({ assignee_id: userId });
                }}
                viewer={viewer}
                knownPeople={rows.flatMap((row) =>
                  row.assignee_id ? [{ id: row.assignee_id }] : [],
                )}
                label="Assignee"
                disabled={write.disabled}
              />
            )}
            {property === 'Type' && (
              <div className="flex flex-col gap-1">
                {types.data
                  ?.filter((t) => !t.archived_at)
                  .map((type) => (
                    <Button
                      key={type.key}
                      variant="ghost"
                      aria-pressed={task.type === type.key}
                      onClick={() => {
                        apply({ type: type.key });
                      }}
                    >
                      {type.label}
                    </Button>
                  ))}
              </div>
            )}
            {property === 'Tags' && (
              <>
                {JSON.stringify(task.labels.map((l) => l.name)) !== JSON.stringify(baseLabels) && (
                  <div role="status" className="text-sm text-fg-2">
                    <p>The tags changed while you were editing.</p>
                    <Button
                      size="sm"
                      onClick={() => {
                        const next = task.labels.map((l) => l.name);
                        setNames(next);
                        setBaseLabels(next);
                      }}
                    >
                      Use new tags: {task.labels.map((l) => l.name).join(', ') || 'No tags'}
                    </Button>
                  </div>
                )}
                <TagCombobox
                  catalog={labels.data ?? []}
                  value={names}
                  onChange={setNames}
                  canCreate
                />
                <Button
                  variant="primary"
                  onClick={() => {
                    apply(
                      {
                        labels: names.map(
                          (name) =>
                            labels.data?.find((l) => l.name === name) ??
                            task.labels.find((l) => l.name === name) ?? {
                              id: `pending:${name}`,
                              name,
                              color: 'var(--s1)',
                            },
                        ),
                      },
                      { labels: names },
                    );
                  }}
                >
                  Apply
                </Button>
              </>
            )}
            {property === 'Due' && (
              <form
                className="space-y-3"
                onSubmit={(event) => {
                  event.preventDefault();
                  apply({ due_date: due || null });
                }}
              >
                <label htmlFor={id} className="block text-sm text-fg-2">
                  Due date
                </label>
                <Input
                  id={id}
                  type="date"
                  value={due}
                  onChange={(e) => {
                    setDue(e.target.value);
                  }}
                />
                {task.due_date !== baseDue && (
                  <div role="status" className="text-sm text-fg-2">
                    <p>The due date changed while you were editing.</p>
                    <Button
                      size="sm"
                      onClick={() => {
                        setDue(task.due_date ?? '');
                        setBaseDue(task.due_date);
                      }}
                    >
                      Use new due date: {task.due_date ?? 'No due date'}
                    </Button>
                  </div>
                )}
                <div className="flex gap-2">
                  <Button variant="primary" type="submit">
                    Apply
                  </Button>
                  <Button
                    onClick={() => {
                      apply({ due_date: null });
                    }}
                  >
                    Clear due date
                  </Button>
                </div>
              </form>
            )}
            {property === 'Parent' && (
              <ParentTaskPicker
                value={task.parent ?? null}
                exclude={task.key}
                onChange={(parent) => {
                  apply({ parent });
                }}
              />
            )}
          </fieldset>
          {(labels.error ?? types.error ?? entity.error) && (
            <p role="alert" className="text-sm text-bad-ink">
              {(labels.error ?? types.error ?? entity.error)?.message}
            </p>
          )}
          {write.label && (
            <p role="status" className="text-sm text-fg-2">
              {write.label}
            </p>
          )}
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}
