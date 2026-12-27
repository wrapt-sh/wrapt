import {
  toUploadError,
  uploadFile,
  UploadError,
  type UploadProgress,
} from '@wrapt/api-client/files';
import { toApiError } from '@wrapt/api-client/query';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
  cn,
} from '@wrapt/ui';
import { Download, FileText, Paperclip, Trash2 } from 'lucide-react';
import { useEffect, useId, useRef, useState } from 'react';
import { useWriteState } from '@/shell/sdk';
import { invalidateTasks, removeTaskFile, taskFilesRequest } from '../api';
import type { Person } from '../model/people';
import type { TaskAttachment } from '../types';

const ROW =
  'flex min-w-0 flex-wrap items-center gap-2 rounded-sm border border-line px-2.5 py-[7px]';
/** A file in the task view (mockup `.tv-file`). */
const TILE =
  'inline-flex min-h-7.5 max-w-full min-w-0 items-center gap-1.75 rounded-[7px] border border-line px-2.5 py-0.5 text-[12.5px]';

const MAX_BYTES = 100 * 1024 ** 2;
type Transfer = {
  id: string;
  file: File;
  progress: UploadProgress;
  error?: UploadError | undefined;
  pending: boolean;
};
export function fileSize(bytes: number): string {
  if (bytes < 1024) return `${String(bytes)} B`;
  const divisor = bytes < 1024 ** 2 ? 1024 : 1024 ** 2;
  return `${new Intl.NumberFormat('en-US', { maximumFractionDigits: 1 }).format(bytes / divisor)} ${divisor === 1024 ? 'KB' : 'MB'}`;
}

/** Standalone drawer section; the task response remains the authority for the file list. */
export function TaskAttachments({
  taskKey,
  attachments,
  viewer,
  people = [],
  upload = uploadFile,
  resource,
}: {
  /**
   * The task view's Attachments: files as tiles under a heading with their count, and nothing at
   * all without one. No attach button; `onReady` publishes the file chooser opener and the upload
   * entry point (and `null` when this list goes away) so the Links "+" menu and the Activity
   * composer can use them.
   */
  resource?: {
    onReady: (api: { openPicker: () => void; accept: (files: File[]) => void } | null) => void;
  };
  taskKey: string;
  attachments: readonly TaskAttachment[] | null;
  viewer: Person;
  people?: readonly Person[];
  /** Deterministic upload states in stories, using the same progress/cancel contract. */
  upload?: typeof uploadFile;
}) {
  const write = useWriteState();
  const inputId = useId();
  const [transfers, setTransfers] = useState<Transfer[]>([]);
  const [removing, setRemoving] = useState<TaskAttachment>();
  const [deleting, setDeleting] = useState(false);
  const [removeError, setRemoveError] = useState<string>();
  const controllers = useRef(new Map<string, AbortController>());
  useEffect(() => {
    const running = controllers.current;
    return () => {
      for (const controller of running.values()) controller.abort();
    };
  }, []);
  const update = (id: string, patch: Partial<Transfer>) => {
    setTransfers((previous) =>
      previous.map((transfer) => (transfer.id === id ? { ...transfer, ...patch } : transfer)),
    );
  };
  const start = async (transfer: Transfer) => {
    if (write.disabled) return;
    const controller = new AbortController();
    controllers.current.set(transfer.id, controller);
    update(transfer.id, { pending: true, error: undefined });
    try {
      await upload({
        file: transfer.file,
        ownerRef: taskKey,
        purpose: 'attachment',
        request: taskFilesRequest,
        signal: controller.signal,
        ...(transfer.error?.uploadId && ['network', 'server'].includes(transfer.error.kind)
          ? { uploadId: transfer.error.uploadId }
          : {}),
        onProgress: (progress) => {
          update(transfer.id, { progress });
        },
      });
      await invalidateTasks([taskKey]);
      setTransfers((previous) => previous.filter((item) => item.id !== transfer.id));
    } catch (error) {
      update(transfer.id, { pending: false, error: toUploadError(error) });
    } finally {
      controllers.current.delete(transfer.id);
    }
  };
  const accept = (files: Iterable<File>) => {
    if (write.disabled) return;
    for (const file of files) {
      const transfer: Transfer = {
        id: crypto.randomUUID(),
        file,
        progress: { loaded: 0, total: file.size },
        pending: file.size <= MAX_BYTES,
        ...(file.size > MAX_BYTES
          ? {
              error: new UploadError('too_large', {
                message: 'The file exceeds the 100 MB attachment limit.',
              }),
            }
          : {}),
      };
      setTransfers((previous) => [...previous, transfer]);
      if (file.size <= MAX_BYTES) void start(transfer);
    }
  };
  const onReady = resource?.onReady;
  // No dependency list: `accept` closes over the latest write state and is re-published each render.
  useEffect(() => {
    if (!onReady) return;
    onReady({
      openPicker: () => {
        document.getElementById(inputId)?.click();
      },
      accept: (files) => {
        accept(files);
      },
    });
    return () => {
      onReady(null);
    };
  });
  if (attachments === null) return null;
  const empty = attachments.length + transfers.length === 0;
  const row = resource ? TILE : ROW;
  return (
    <div
      className={
        resource
          ? empty
            ? 'contents'
            : 'flex flex-col gap-1.5 text-md'
          : 'flex flex-col gap-2 text-md'
      }
    >
      {!resource ? (
        <h3 className="mb-px text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">
          Attachments
        </h3>
      ) : empty ? null : (
        <div className="flex min-h-6 items-center gap-2">
          <h3 className="text-md font-semibold">Attachments</h3>
          {attachments.length > 0 && (
            <span className="text-sm text-fg-3 tabular-nums">{attachments.length}</span>
          )}
        </div>
      )}
      <div
        role="group"
        aria-label="Attachments drop zone"
        className={
          resource ? (empty ? 'contents' : 'flex flex-wrap gap-1.5') : 'flex flex-col gap-2'
        }
        onDragOver={(event) => {
          event.preventDefault();
        }}
        onDrop={(event) => {
          event.preventDefault();
          accept(event.dataTransfer.files);
        }}
      >
        {attachments.length === 0 && !resource && <p className="text-fg-3">No attachments yet.</p>}
        {attachments.map((file) => {
          const author =
            file.created_by === viewer.id
              ? 'Me'
              : (file.created_by_name ??
                people.find((person) => person.id === file.created_by)?.name ??
                'Unknown person');
          return (
            <div
              key={file.id}
              className={row}
              title={resource ? `${file.filename} · ${author}` : undefined}
            >
              {file.content_type.startsWith('image/') ? (
                <img
                  src={file.content_url}
                  alt={file.filename}
                  className={
                    resource
                      ? 'max-h-14 w-auto max-w-20 rounded-xs object-contain'
                      : 'max-h-24 w-20 rounded-xs object-contain'
                  }
                />
              ) : (
                <Icon icon={FileText} size={14} className="shrink-0 text-fg-3" />
              )}
              <span className={resource ? 'min-w-0 truncate' : 'min-w-0 flex-1 break-words'}>
                {file.filename}
              </span>
              <span className="shrink-0 text-sm text-fg-3">{fileSize(file.size_bytes)}</span>
              <span className={resource ? 'sr-only' : 'text-sm text-fg-3'}>{author}</span>
              <a
                href={file.content_url}
                download={file.filename}
                aria-label={`Download ${file.filename}`}
                className={cn(
                  'inline-flex items-center justify-center rounded-sm text-fg-2 hover:bg-hover',
                  resource ? '-mr-1 size-6 max-md:size-9' : 'size-7',
                )}
              >
                <Icon icon={Download} size={14} />
              </a>
              <Button
                variant="ghost"
                size="sm"
                className={resource ? '-mr-1.5 h-6 px-1.5 max-md:h-9' : undefined}
                aria-label={`Remove ${file.filename}`}
                disabled={write.disabled}
                title={write.label ?? undefined}
                onClick={() => {
                  setRemoveError(undefined);
                  setRemoving(file);
                }}
              >
                <Icon icon={Trash2} size={14} />
              </Button>
            </div>
          );
        })}
        {transfers.map((transfer) => (
          <div key={transfer.id} className={row}>
            <span className="min-w-0 flex-1 break-words">{transfer.file.name}</span>
            {transfer.pending ? (
              <>
                <progress
                  aria-label={`Uploading ${transfer.file.name}`}
                  max={100}
                  value={
                    transfer.progress.total
                      ? Math.round((100 * transfer.progress.loaded) / transfer.progress.total)
                      : 0
                  }
                  className="h-1 w-20 accent-accent"
                />
                <Button
                  variant="ghost"
                  size="sm"
                  aria-label={`Cancel upload of ${transfer.file.name}`}
                  onClick={() => {
                    controllers.current.get(transfer.id)?.abort();
                  }}
                >
                  Cancel
                </Button>
              </>
            ) : (
              <>
                <p
                  role={transfer.error?.kind === 'aborted' ? 'status' : 'alert'}
                  className="text-sm text-fg-2"
                >
                  {transfer.error?.message}
                </p>
                {transfer.file.size <= MAX_BYTES && (
                  <Button
                    size="sm"
                    disabled={write.disabled}
                    aria-label={`Retry upload of ${transfer.file.name}`}
                    onClick={() => {
                      void start(transfer);
                    }}
                  >
                    Retry
                  </Button>
                )}
              </>
            )}
          </div>
        ))}
        <div
          className={resource ? 'contents' : 'flex flex-wrap items-center gap-2 text-sm text-fg-3'}
        >
          <input
            id={inputId}
            type="file"
            multiple
            tabIndex={-1}
            aria-label="Attach files"
            className="sr-only"
            disabled={write.disabled}
            onChange={(event) => {
              accept(event.target.files ?? []);
              event.target.value = '';
            }}
          />
          {!resource && (
            <>
              <Button
                size="sm"
                disabled={write.disabled}
                title={write.label ?? undefined}
                onClick={() => {
                  document.getElementById(inputId)?.click();
                }}
              >
                <Icon icon={Paperclip} size={14} />
                Attach files
              </Button>
              <span>Drop files here · up to 100 MB each</span>
            </>
          )}
        </div>
      </div>
      {removing && (
        <Dialog
          open
          onOpenChange={(open) => {
            if (!open && !deleting) setRemoving(undefined);
          }}
        >
          <DialogContent>
            <DialogHeader>
              <DialogTitle>Remove {removing.filename}?</DialogTitle>
            </DialogHeader>
            <DialogBody>
              <p className="text-md text-fg-2">This file will be removed from {taskKey}.</p>
              {removeError && (
                <p role="alert" className="mt-2 text-sm text-bad-ink">
                  {removeError}
                </p>
              )}
            </DialogBody>
            <DialogFooter>
              <Button
                disabled={deleting}
                onClick={() => {
                  setRemoving(undefined);
                }}
              >
                Keep file
              </Button>
              <Button
                variant="primary"
                disabled={deleting || write.disabled}
                onClick={() => {
                  setDeleting(true);
                  void removeTaskFile(taskKey, removing.id)
                    .then(() => {
                      setRemoving(undefined);
                    })
                    .catch((error: unknown) => {
                      setRemoveError(toApiError(error).message);
                    })
                    .finally(() => {
                      setDeleting(false);
                    });
                }}
              >
                {deleting ? 'Removing…' : 'Remove file'}
              </Button>
            </DialogFooter>
          </DialogContent>
        </Dialog>
      )}
    </div>
  );
}
