import { newIdempotencyKey } from '@wrapt/api-client/query';
import { convertToRefCard } from '@wrapt/board-engine';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
  Textarea,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useState, useSyncExternalStore, type SyntheticEvent } from 'react';
import { guardedMutationFn, invalidateQueries, notify } from '@/shell/sdk';
import { errorDetail } from '../../errors';
import { Cell, type BoardUi } from '../board-ui';
import {
  canConvertToTask,
  createTaskFromItem,
  taskDraft,
  TASK_TITLE_MAX,
  type CreatedTask,
  type TaskDraft,
} from './convert';

/** The item the Convert to task dialog is open for (null when closed). */
export const convertRequest = new Cell<string | null>(null);

export function useConvertRequest(): string | null {
  return useSyncExternalStore(convertRequest.subscribe, convertRequest.get, convertRequest.get);
}

/**
 * Replaces the item with the card of the new task: one transaction, so one undo restores the
 * sticky with its text and style. Returns false when the item can no longer be converted.
 */
export function applyConversion(ui: BoardUi, itemId: string, task: CreatedTask): boolean {
  const store = ui.session.store;
  store.gestureEnd();
  const done = convertToRefCard(store, itemId, task.key, task.title);
  store.gestureEnd();
  return done;
}

/** The Convert to task dialog of the open board, when one was asked for. */
export function ConvertToTaskHost({ ui, boardKey }: { ui: BoardUi; boardKey: string }) {
  const id = useConvertRequest();
  const item = id === null ? undefined : ui.session.store.item(id);
  if (id === null || !canConvertToTask(item)) return null;
  return <ConvertToTaskDialog key={id} ui={ui} boardKey={boardKey} itemId={id} />;
}

/**
 * Convert to task (BRD-FR-34): creates a task from a sticky or card through `POST /tasks` with the
 * board as its source (`source: { ref: <board>, anchor: "#<item>" }`), then replaces the item with
 * a Wrapt card of the new task. On failure the item is unchanged and the error is shown. One
 * `Idempotency-Key` per dialog, so a double submit creates one task.
 */
export function ConvertToTaskDialog({
  ui,
  boardKey,
  itemId,
}: {
  ui: BoardUi;
  boardKey: string;
  itemId: string;
}) {
  const [initial] = useState<TaskDraft>(() => {
    const item = ui.session.store.item(itemId);
    return item ? taskDraft(item) : { title: '', description: '' };
  });
  const [idempotencyKey] = useState(newIdempotencyKey);
  const [title, setTitle] = useState(initial.title);
  const [description, setDescription] = useState(initial.description);
  const [shown, setShown] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const close = (): void => {
    convertRequest.set(null);
  };
  const titleProblem =
    title.trim() === ''
      ? 'Enter a title.'
      : title.trim().length > TASK_TITLE_MAX
        ? `Use at most ${String(TASK_TITLE_MAX)} characters.`
        : undefined;

  const create = useMutation({
    mutationFn: guardedMutationFn(() =>
      createTaskFromItem(boardKey, itemId, { title, description }, idempotencyKey),
    ),
    onSuccess: (task: CreatedTask) => {
      void invalidateQueries({ predicate: (q) => q.queryKey[0] === 'tasks' });
      const converted = applyConversion(ui, itemId, task);
      notify({
        title: converted ? `Created ${task.key}` : `Created ${task.key}, the item was not changed`,
        description: task.title,
        action: {
          label: `Open ${task.key}`,
          onClick: () => {
            ui.options.openRef?.(task.key);
          },
        },
      });
      close();
    },
    onError: (failure: unknown) => {
      setError(errorDetail(failure, 'Could not create the task.'));
    },
  });

  const submit = (event: SyntheticEvent): void => {
    event.preventDefault();
    setShown(true);
    setError(null);
    if (titleProblem !== undefined || create.isPending || create.isSuccess) return;
    create.mutate(undefined);
  };

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open && !create.isPending) close();
      }}
    >
      <DialogContent>
        <form onSubmit={submit} noValidate className="contents">
          <DialogHeader>
            <DialogTitle>Convert to task</DialogTitle>
            <DialogDescription>
              Creates a task from this item and replaces the item with its card.
            </DialogDescription>
          </DialogHeader>
          <DialogBody>
            <div className="flex flex-col gap-1.5">
              <label htmlFor="convert-title" className="text-sm font-medium text-fg-2">
                Title
              </label>
              <Input
                id="convert-title"
                value={title}
                aria-invalid={shown && titleProblem !== undefined}
                onChange={(event) => {
                  setTitle(event.target.value);
                }}
              />
              {shown && titleProblem !== undefined && (
                <p className="text-sm text-bad-ink">{titleProblem}</p>
              )}
            </div>
            <div className="flex flex-col gap-1.5">
              <label htmlFor="convert-description" className="text-sm font-medium text-fg-2">
                Description
              </label>
              <Textarea
                id="convert-description"
                rows={4}
                value={description}
                onChange={(event) => {
                  setDescription(event.target.value);
                }}
              />
            </div>
            {error !== null && (
              <p role="alert" className="text-sm text-bad-ink">
                {error}
              </p>
            )}
          </DialogBody>
          <DialogFooter>
            <Button type="button" variant="ghost" onClick={close} disabled={create.isPending}>
              Cancel
            </Button>
            <Button type="submit" disabled={create.isPending || create.isSuccess}>
              {create.isPending ? 'Creating…' : 'Create task'}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
