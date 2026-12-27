import { Button } from '@wrapt/ui';
import { useState } from 'react';
import { useOptimisticPatch } from '@/shell/sdk';
import { acceptTask, dismissTask, restoreTask } from '../api';
import { useTaskCommand } from '../hooks/use-task-command';
import { taskKeyboardTarget } from '../hooks/use-task-navigation';
import type { Task, TaskSummary } from '../types';
import { TaskPickerDialog } from './TaskPickerDialog';
import { TaskShortcut } from './TaskShortcut';
import { canRestoreSuggestion } from './SuggestionDetails';

export function SuggestionActions({
  task,
  active = false,
  onEdit,
}: {
  task: Task;
  active?: boolean;
  onEdit?: () => void;
}) {
  const [merging, setMerging] = useState(false);
  const [target, setTarget] = useState<TaskSummary>();
  const command = useTaskCommand();
  const accept = useOptimisticPatch<Task>(task.key, {
    module: 'tasks',
    collection: 'tasks',
    patch: (body, { idempotencyKey }) => acceptTask(task.key, body, idempotencyKey),
  });
  const disabled = command.disabled || accept.isPending;
  const acceptInto = (status: 'todo' | 'backlog') => {
    if (!disabled && task.status === 'suggested') accept.mutate({ status }, { body: { status } });
  };
  const dismiss = () => {
    if (task.status === 'suggested')
      command.execute((key) => dismissTask(task.key, { reason: 'dismissed' }, key));
  };
  const merge = () => {
    if (!disabled) setMerging(true);
  };
  const shortcuts = [
    {
      keys: '1',
      label: 'Accept suggestion',
      run: () => {
        acceptInto('todo');
      },
    },
    {
      keys: '2',
      label: 'Accept suggestion to Backlog',
      run: () => {
        acceptInto('backlog');
      },
    },
    { keys: 'm', label: 'Merge suggestion', run: merge },
    { keys: 'd', label: 'Dismiss suggestion', run: dismiss },
    {
      keys: 'e',
      label: 'Edit suggestion',
      run: () => {
        onEdit?.();
      },
    },
  ];
  return (
    <>
      {active &&
        task.status === 'suggested' &&
        shortcuts.map((binding) => (
          <TaskShortcut
            key={binding.keys}
            id={`suggestion-${binding.keys}`}
            {...binding}
            when={() => !disabled && !merging && taskKeyboardTarget()}
          />
        ))}
      <div className="flex flex-wrap gap-2">
        {task.status === 'suggested' ? (
          <>
            <Button
              size="sm"
              variant="primary"
              disabled={disabled}
              title={command.reason ?? undefined}
              onClick={() => {
                acceptInto('todo');
              }}
            >
              Accept
            </Button>
            <Button
              size="sm"
              disabled={disabled}
              onClick={() => {
                acceptInto('backlog');
              }}
            >
              Accept to Backlog
            </Button>
            <Button size="sm" variant="ghost" disabled={disabled} onClick={merge}>
              Merge into…
            </Button>
            <Button size="sm" variant="ghost" disabled={disabled} onClick={dismiss}>
              Dismiss
            </Button>
            {onEdit && (
              <Button size="sm" variant="ghost" onClick={onEdit}>
                Edit
              </Button>
            )}
          </>
        ) : canRestoreSuggestion(task) ? (
          <Button
            size="sm"
            disabled={disabled}
            title={command.reason ?? undefined}
            onClick={() => {
              command.execute((key) => restoreTask(task.key, key));
            }}
          >
            Restore
          </Button>
        ) : (
          <p className="text-sm text-fg-2">The 30 day restore window has expired.</p>
        )}
      </div>
      {!merging && command.detail && (
        <p role="alert" className="text-sm text-bad-ink">
          {command.detail}
        </p>
      )}
      {merging && (
        <TaskPickerDialog
          title={`Merge ${task.key} into…`}
          exclude={task.key}
          selected={target}
          onSelect={setTarget}
          onClose={() => {
            setMerging(false);
          }}
          disabled={disabled}
        >
          <Button
            variant="primary"
            disabled={!target || disabled}
            onClick={() => {
              if (target)
                command.execute(
                  (key) =>
                    dismissTask(task.key, { reason: 'duplicate', merged_into: target.key }, key),
                  () => {
                    setMerging(false);
                  },
                );
            }}
          >
            Merge suggestion
          </Button>
          {command.detail && (
            <p role="alert" className="text-sm text-bad-ink">
              {command.detail}
            </p>
          )}
        </TaskPickerDialog>
      )}
    </>
  );
}
