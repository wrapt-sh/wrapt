import { uploadFile } from '@wrapt/api-client/files';
import type { EditorHostServices } from '@wrapt/editor';
import { Button, Dialog, DialogBody, DialogContent, DialogHeader, DialogTitle } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { useRef } from 'react';
import {
  EntityChip,
  invalidateQueries,
  searchPeople,
  usePeek,
  useShortcutScope,
  useWriteState,
} from '@/shell/sdk';
import {
  createTask,
  invalidateTasks,
  labelsQuery,
  taskFilesRequest,
  taskQuery,
  typesQuery,
} from '../api';
import type { NewTaskPrefill } from '../hooks/task-search';
import { notifyLinkFailure } from '../hooks/link-failure';
import { useViewerZone } from '../hooks/use-viewer-zone';
import type { Person } from '../model/people';
import type { CreateTask, Task } from '../types';
import { NewTaskDialogView } from './NewTaskDialogView';
import { TaskShortcut } from './TaskShortcut';

export default function NewTaskDialog({
  prefill,
  viewer,
  seen,
  onClose,
  onCreated,
}: {
  prefill: NewTaskPrefill;
  viewer: Person;
  seen: readonly (string | null | undefined)[];
  onClose: () => void;
  /** Runs after the task exists (create-then-link); a failure keeps the task and offers a retry. */
  onCreated?: ((task: Task) => void | Promise<void>) | undefined;
}) {
  useShortcutScope('overlay:tasks-new');
  const form = useRef<HTMLFormElement>(null);
  const zone = useViewerZone();
  const types = useQuery(typesQuery());
  const labels = useQuery(labelsQuery());
  const write = useWriteState();
  const peek = usePeek();
  const navigate = useNavigate();
  const mutation = useMutation({
    mutationFn: async ({ body, key }: { body: CreateTask; key: string }) => {
      const task = await createTask(body, key);
      await Promise.all([
        ...(body.parent
          ? [invalidateQueries({ queryKey: taskQuery(body.parent).queryKey, exact: true })]
          : []),
        ...(body.labels?.some((name) => !labels.data?.some((label) => label.name === name))
          ? [invalidateQueries({ queryKey: labelsQuery().queryKey, exact: true })]
          : []),
      ]);
      try {
        await onCreated?.(task);
      } catch (error) {
        notifyLinkFailure(task, error);
        onClose();
      }
      return task;
    },
  });
  const services: EditorHostServices = {
    searchRefs: () => Promise.resolve([]),
    searchPeople,
    renderChip: (ref) => <EntityChip refId={ref} />,
    openRef: (ref, mode) => {
      if (mode === 'peek') void peek.open(ref);
      else void navigate({ to: `/r/${ref}` });
    },
  };
  // One queued file: upload the bytes, save the attachment link on the created task, refresh it.
  const upload = async (file: File, taskKey: string) => {
    await uploadFile({
      file,
      ownerRef: taskKey,
      purpose: 'attachment',
      request: taskFilesRequest,
    });
    await invalidateTasks([taskKey]);
  };
  const error = types.error ?? labels.error;
  return (
    <>
      <TaskShortcut
        id="new-submit"
        keys="mod+enter"
        label="Create task"
        scope="overlay:tasks-new"
        run={() => form.current?.requestSubmit()}
      />
      <TaskShortcut
        id="new-close"
        keys="esc"
        label="Close New task"
        scope="overlay:tasks-new"
        run={() => {
          // Escape closes an open picker first; the window closes on the next one.
          if (document.querySelector('[data-slot="menu-content"], [data-slot="popover-content"]'))
            return;
          onClose();
        }}
      />
      {types.data && labels.data ? (
        <NewTaskDialogView
          prefill={prefill}
          viewer={viewer}
          seen={seen}
          zone={zone}
          types={types.data}
          labels={labels.data}
          services={services}
          formRef={form}
          disabled={write.disabled}
          disabledReason={write.label}
          onCreate={(body, key) => mutation.mutateAsync({ body, key })}
          upload={upload}
          onClose={onClose}
        />
      ) : (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open) onClose();
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>New task</DialogTitle>
            </DialogHeader>
            <DialogBody>
              {error ? (
                <>
                  <p role="alert" className="text-sm text-bad-ink">
                    {error.message}
                  </p>
                  <Button
                    onClick={() => {
                      void types.refetch();
                      void labels.refetch();
                    }}
                  >
                    Retry
                  </Button>
                </>
              ) : (
                <div
                  role="status"
                  aria-label="Loading task details"
                  className="h-40 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
                />
              )}
            </DialogBody>
          </DialogContent>
        </Dialog>
      )}
    </>
  );
}
