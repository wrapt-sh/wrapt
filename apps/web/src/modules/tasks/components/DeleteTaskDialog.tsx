import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useState } from 'react';
import { useShortcutScope, useWriteState } from '@/shell/sdk';
import { useTaskActions } from '../hooks/use-task-actions';
import type { TaskSummary } from '../types';
import { TaskShortcut } from './TaskShortcut';

/**
 * "Delete T-n?" with Cancel and Delete: the one confirmation behind the context menu item and the
 * Cmd+Backspace shortcut. Deleting is a soft delete (the 30-day trash); the server decides who may.
 */
export function DeleteTaskDialog({
  task,
  onClose,
  onDeleted,
}: {
  task: TaskSummary;
  onClose: () => void;
  onDeleted?: (() => void) | undefined;
}) {
  useShortcutScope('overlay:tasks-picker');
  const actions = useTaskActions(task);
  const write = useWriteState();
  const [busy, setBusy] = useState(false);
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !busy) onClose();
      }}
    >
      <TaskShortcut
        id="delete-close"
        keys="esc"
        label="Close delete prompt"
        scope="overlay:tasks-picker"
        run={() => {
          if (!busy) onClose();
        }}
      />
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Delete {task.key}?</DialogTitle>
          <DialogDescription>
            {task.title} moves to the trash. It can be restored for 30 days.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter className="mt-4">
          <Button disabled={busy} onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="primary"
            disabled={busy || write.disabled}
            title={write.label ?? undefined}
            onClick={() => {
              setBusy(true);
              void actions.remove().then((deleted) => {
                setBusy(false);
                if (deleted) onDeleted?.();
                onClose();
              });
            }}
          >
            Delete
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
