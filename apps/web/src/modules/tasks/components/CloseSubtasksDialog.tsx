import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useShortcutScope, useWriteState } from '@/shell/sdk';
import { batchUpdate, subtasksQuery } from '../api';
import { TaskShortcut } from './TaskShortcut';

export function CloseSubtasksDialog({
  taskKey,
  count,
  onClose,
}: {
  taskKey: string;
  count: number;
  onClose: () => void;
}) {
  useShortcutScope('overlay:tasks-picker');
  const client = useQueryClient();
  const write = useWriteState();
  const mutation = useMutation({
    mutationFn: async ({ key }: { key: string }) => {
      const children = [];
      let cursor: string | null | undefined;
      do {
        const page = await client.query(subtasksQuery(taskKey, cursor));
        children.push(
          ...page.items.filter((t) => !['done', 'canceled', 'suggested'].includes(t.status)),
        );
        cursor = page.next_cursor;
      } while (cursor);
      if (children.length > 200)
        throw new Error('More than 200 open sub-tasks. Close them from the task list.');
      if (!children.length) return;
      const results = await batchUpdate(
        {
          items: children.map((t) => ({
            key: t.key,
            patch: { status: 'done', cancel_reason: null },
          })),
        },
        key,
      );
      const failed = results.find((r) => r.status !== 200);
      if (failed) throw new Error(failed.problem?.detail ?? `Could not close ${failed.key}.`);
    },
    onSuccess: onClose,
  });
  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <TaskShortcut
        id="close-children"
        keys="esc"
        label="Close sub-task prompt"
        scope="overlay:tasks-picker"
        run={onClose}
      />
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Also mark {count} sub-tasks done?</DialogTitle>
        </DialogHeader>
        <DialogBody>
          <p className="text-md text-fg-2">
            The parent is done. Choose whether to complete its open sub-tasks too.
          </p>
          {mutation.error && (
            <p role="alert" className="mt-2 text-sm text-bad-ink">
              {toApiError(mutation.error).message}
            </p>
          )}
          {write.label && <p role="status">{write.label}</p>}
        </DialogBody>
        <DialogFooter>
          <Button onClick={onClose}>Only this task</Button>
          <Button
            variant="primary"
            disabled={write.disabled || mutation.isPending}
            onClick={() => {
              mutation.mutate({ key: newIdempotencyKey() });
            }}
          >
            Mark sub-tasks done
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
