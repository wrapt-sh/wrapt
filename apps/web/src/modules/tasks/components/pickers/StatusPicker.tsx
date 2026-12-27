import { useQuery } from '@tanstack/react-query';
import { useState } from 'react';
import { taskQuery } from '../../api';
import { isFullTask } from '../../hooks/use-task-panel';
import { cancelReasonLabel, STATUSES, statusLabel } from '../../model/status';
import type { CancelReason, TaskStatus, TaskSummary } from '../../types';
import { taskCancellationReasons } from '../task-cancellation';
import { TaskLoading } from '../TaskLoading';
import { TaskStatusIcon } from '../TaskStatus';
import type { PickerBaseProps } from './picker-types';
import { PickerList, type PickerOption } from '@wrapt/ui';
import { useGuardedApply } from './use-guarded-apply';

export interface StatusPickerProps extends PickerBaseProps {
  task: TaskSummary;
}

const STATUS_OPTIONS: PickerOption[] = STATUSES.filter((s) => s !== 'suggested').map((status) => ({
  value: status,
  label: statusLabel(status),
  icon: <TaskStatusIcon status={status} />,
}));

/**
 * Every status but Suggested. Choosing Canceled opens the reason step in the same component;
 * the full task is loaded for it when the row is only a summary (as the dialog picker does).
 */
export function StatusPicker({ task, onApply, focusOnOpen, onBack, onEscape }: StatusPickerProps) {
  const { apply, notice } = useGuardedApply(onApply);
  const [canceling, setCanceling] = useState(false);
  const entity = useQuery({
    ...taskQuery(task.key),
    enabled: canceling && !isFullTask(task),
  });
  const full = isFullTask(task) ? task : entity.data;
  if (task.status === 'suggested') {
    return (
      <p className="px-3 py-2 text-md text-fg-2">
        Accept or dismiss this task from its suggestion panel.
      </p>
    );
  }
  if (canceling) {
    return (
      <>
        {full ? (
          <PickerList
            label="Why was this task canceled…"
            options={taskCancellationReasons(full).map((reason) => ({
              value: reason,
              label: cancelReasonLabel(reason),
            }))}
            selected={[]}
            focusOnOpen
            onBack={() => {
              setCanceling(false);
            }}
            onEscape={() => {
              setCanceling(false);
            }}
            onPick={(reason) => {
              apply({
                status: 'canceled',
                cancel_reason: reason as CancelReason,
              });
            }}
            footer={notice}
          />
        ) : entity.error ? (
          <p role="alert" className="px-3 py-2 text-sm text-bad-ink">
            {entity.error.message}
          </p>
        ) : (
          <div className="p-2">
            <TaskLoading label="Loading cancellation reasons" />
          </div>
        )}
      </>
    );
  }
  return (
    <PickerList
      label="Change status to…"
      options={STATUS_OPTIONS}
      selected={[task.status]}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={(value) => {
        const status = value as TaskStatus;
        if (status === 'canceled') setCanceling(true);
        else apply({ status, cancel_reason: null });
      }}
      footer={notice}
    />
  );
}
