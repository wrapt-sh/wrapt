import { Dialog, DialogBody, DialogContent, DialogHeader, DialogTitle } from '@wrapt/ui';
import type { ReactNode } from 'react';
import { useShortcutScope } from '@/shell/sdk';
import type { TaskSummary } from '../types';
import { ParentTaskPicker } from './ParentTaskPicker';
import { TaskShortcut } from './TaskShortcut';

export function TaskPickerDialog({
  title,
  exclude,
  selected,
  onSelect,
  onClose,
  disabled = false,
  children,
}: {
  title: string;
  exclude: string;
  selected: TaskSummary | undefined;
  onSelect: (task: TaskSummary) => void;
  onClose: () => void;
  disabled?: boolean;
  children: ReactNode;
}) {
  useShortcutScope('overlay:tasks-picker');
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <TaskShortcut
        id="task-link-close"
        keys="esc"
        label="Close task picker"
        scope="overlay:tasks-picker"
        run={onClose}
      />
      <DialogContent>
        <DialogHeader>
          <DialogTitle>{title}</DialogTitle>
        </DialogHeader>
        <DialogBody className="space-y-3">
          <fieldset disabled={disabled} className="space-y-3">
            <legend className="sr-only">Choose a task</legend>
            <ParentTaskPicker
              label="Task"
              allowClear={false}
              value={selected?.key ?? null}
              exclude={exclude}
              onChange={(_key, task) => {
                if (task) onSelect(task);
              }}
            />
            {children}
          </fieldset>
        </DialogBody>
      </DialogContent>
    </Dialog>
  );
}
