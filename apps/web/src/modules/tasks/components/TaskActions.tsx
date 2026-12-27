import {
  Button,
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  Menu,
  MenuContent,
  MenuItem,
  MenuTrigger,
} from '@wrapt/ui';
import { Bell, MoreHorizontal } from 'lucide-react';
import { useState } from 'react';
import { useShortcutScope } from '@/shell/sdk';
import { archiveTask, subscribe, unarchiveTask, unsubscribe } from '../api';
import { useTaskCommand } from '../hooks/use-task-command';
import { branchName } from '../model/branch';
import type { Task } from '../types';
import { TaskShortcut } from './TaskShortcut';

/** Subscribe or unsubscribe; it lives in the Activity header (the stream's `headerActions`). */
export function TaskSubscribeButton({ task }: { task: Task }) {
  const command = useTaskCommand();
  return (
    <>
      <Button
        size="sm"
        variant="ghost"
        aria-pressed={task.subscribed}
        disabled={command.disabled}
        title={command.reason ?? undefined}
        onClick={() => {
          command.execute((key) =>
            task.subscribed ? unsubscribe(task.key, key) : subscribe(task.key, key),
          );
        }}
      >
        <Icon icon={Bell} size={14} />
        {task.subscribed ? 'Unsubscribe' : 'Subscribe'}
      </Button>
      {command.detail && (
        <p role="alert" className="text-sm text-bad-ink">
          {command.detail}
        </p>
      )}
    </>
  );
}

/** The "..." menu: copy key and branch name, archive and delete. */
export function TaskActions({
  task,
  canDelete,
  onDelete,
  onCopy,
}: {
  task: Task;
  canDelete: boolean;
  onDelete: () => void;
  onCopy: (value: string) => void;
}) {
  const command = useTaskCommand();
  const [confirm, setConfirm] = useState(false);
  return (
    <div className="relative flex items-center">
      <Menu>
        <MenuTrigger
          render={<Button size="icon-sm" variant="ghost" />}
          aria-label="Task actions"
          disabled={command.disabled}
          title={command.reason ?? 'Task actions'}
        >
          <Icon icon={MoreHorizontal} size={15} />
        </MenuTrigger>
        <MenuContent>
          <MenuItem
            onClick={() => {
              onCopy(task.key);
            }}
          >
            Copy key
          </MenuItem>
          <MenuItem
            onClick={() => {
              onCopy(branchName(task.key, task.title));
            }}
          >
            Copy branch name
          </MenuItem>
          <MenuItem
            onClick={() => {
              command.execute((key) =>
                task.archived_at ? unarchiveTask(task.key, key) : archiveTask(task.key, key),
              );
            }}
          >
            {task.archived_at ? 'Unarchive' : 'Archive'}
          </MenuItem>
          {canDelete && (
            <MenuItem
              onClick={() => {
                setConfirm(true);
              }}
            >
              Delete…
            </MenuItem>
          )}
        </MenuContent>
      </Menu>
      {command.detail && (
        // The bar has one line of its own height, so a refusal hangs under it.
        <p
          role="alert"
          className="absolute top-full right-0 z-10 mt-1 w-max max-w-72 rounded-md border border-line-2 bg-surface px-2.5 py-1.5 text-sm text-bad-ink shadow-md"
        >
          {command.detail}
        </p>
      )}
      {confirm && (
        <DeleteConfirmation
          taskKey={task.key}
          disabled={command.disabled}
          onDelete={() => {
            setConfirm(false);
            onDelete();
          }}
          onClose={() => {
            setConfirm(false);
          }}
        />
      )}
    </div>
  );
}

function DeleteConfirmation({
  taskKey,
  disabled,
  onDelete,
  onClose,
}: {
  taskKey: string;
  disabled: boolean;
  onDelete: () => void;
  onClose: () => void;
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
        id="delete-close"
        keys="esc"
        label="Cancel deletion"
        scope="overlay:tasks-picker"
        run={onClose}
      />
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Delete {taskKey}?</DialogTitle>
          <DialogDescription>
            The task leaves every list. You can restore it here for 30 days.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter>
          <Button onClick={onClose}>Cancel</Button>
          <Button variant="primary" disabled={disabled} onClick={onDelete}>
            Delete task
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
