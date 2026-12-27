import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { RichTextEditor, type EditorHostServices } from '@wrapt/editor';
import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Icon,
} from '@wrapt/ui';
import { ChevronRight, Maximize2, Minimize2, Paperclip } from 'lucide-react';
import { Suspense, useId, useLayoutEffect, useRef, useState, type RefObject } from 'react';
import { useCurrentProject } from '@/shell/sdk';
import type { NewTaskPrefill } from '../hooks/task-search';
import type { Person } from '../model/people';
import type {
  CancelReason,
  CreateTask,
  Json,
  LabelRef,
  Priority,
  TaskStatus,
  TaskType,
  TaskVisibility,
} from '../types';
import type { FieldErrors } from './DetailsFields';
import { AttachmentChips, NewTaskPills, type QueuedFile } from './NewTaskPills';

/** Uploads one queued file against the created task and saves the link; rejects on failure. */
export type NewTaskUpload = (file: File, taskKey: string) => Promise<unknown>;

const MAX_ATTACHMENT_BYTES = 100 * 1024 ** 2;

/** The pointers the window has a field for; any other 422 pointer is shown in the failure alert. */
const VISIBLE_POINTERS = [
  '/title',
  '/description_md',
  '/type',
  '/priority',
  '/due_date',
  '/labels',
  '/status',
  '/assignee_id',
];

export interface NewTaskDialogViewProps {
  types: readonly TaskType[];
  labels: readonly LabelRef[];
  viewer: Person;
  /** People seen on the loaded tasks, offered by the Assignee pill next to the viewer. */
  seen?: readonly (string | null | undefined)[];
  /** The viewer's IANA time zone, for the due-date shortcuts; the browser's when omitted. */
  zone?: string | undefined;
  prefill: NewTaskPrefill;
  services: EditorHostServices;
  /** Resolves with the created task (its key receives the queued attachments). */
  onCreate: (body: CreateTask, key: string) => Promise<{ key: string } | undefined>;
  /** Attachments are offered only when the host can upload them. */
  upload?: NewTaskUpload | undefined;
  onClose: () => void;
  formRef?: RefObject<HTMLFormElement | null> | undefined;
  disabled?: boolean | undefined;
  disabledReason?: string | null | undefined;
}

export function NewTaskDialogView({
  types,
  labels: catalog,
  viewer,
  seen = [],
  zone,
  prefill,
  services,
  onCreate,
  upload,
  onClose,
  formRef,
  disabled = false,
  disabledReason,
}: NewTaskDialogViewProps) {
  const id = useId();
  const titleInput = useRef<HTMLInputElement>(null);
  const [title, setTitle] = useState(prefill.title ?? '');
  const [typeKey, setTypeKey] = useState(prefill.type ?? types[0]?.key ?? 'dev');
  const type = types.find((t) => t.key === typeKey);
  // No template for any type: the description starts empty unless a prefill carries one.
  const [description, setDescription] = useState(prefill.description_md ?? '');
  const descriptionEditor = useRef<HTMLDivElement>(null);
  const latestDescription = useRef(description);
  const changeDescription = (markdown: string) => {
    latestDescription.current = markdown;
    setDescription(markdown);
  };
  const flushDescription = () => {
    // The editor's public flush is blur. Read the synchronous onChange ref, since React may
    // batch its state update with this submission (including requestSubmit from a shortcut).
    const active = document.activeElement;
    if (active instanceof HTMLElement && descriptionEditor.current?.contains(active)) active.blur();
    return latestDescription.current;
  };
  const [priority, setPriority] = useState<Priority>(prefill.priority ?? 'none');
  const [labels, setLabels] = useState(prefill.labels ?? []);
  const [due, setDue] = useState<string | null>(prefill.due_date ?? null);
  const [status, setStatus] = useState<TaskStatus>(prefill.status ?? 'todo');
  const [assignee, setAssignee] = useState<string | null>(prefill.assignee_id ?? null);
  // Carried from the prefill, not editable in this window.
  const visibility: TaskVisibility = prefill.visibility ?? 'org';
  const reason: CancelReason = prefill.cancel_reason ?? 'wont_do';
  const parent = prefill.parent ?? null;
  const [custom, setCustom] = useState<Record<string, Json>>(prefill.custom ?? {});
  const [createMore, setCreateMore] = useState(false);
  // The editor may call `create` from a stale closure, so read the latest values from refs.
  const createMoreRef = useRef(createMore);
  const titleRef = useRef(title);
  useLayoutEffect(() => {
    createMoreRef.current = createMore;
    titleRef.current = title;
  });
  const [queue, setQueue] = useState<QueuedFile[]>([]);
  const queueRef = useRef(queue);
  useLayoutEffect(() => {
    queueRef.current = queue;
  });
  const [attachNote, setAttachNote] = useState('');
  // Set once the task exists: from then on the window only finishes the uploads, never re-creates.
  const [createdKey, setCreatedKey] = useState<string | null>(null);
  const createdKeyRef = useRef<string | null>(null);
  const submittedTitle = useRef('');
  const [expanded, setExpanded] = useState(false);
  const [pending, setPending] = useState(false);
  const inFlight = useRef(false);
  const [errors, setErrors] = useState<FieldErrors>({});
  const [failure, setFailure] = useState('');
  const [retry, setRetry] = useState<{ body: CreateTask; key: string } | null>(null);

  const finish = () => {
    if (createMoreRef.current) {
      setTitle((current) => (current.trim() === submittedTitle.current ? '' : current));
      setQueue([]);
      setCreatedKey(null);
      createdKeyRef.current = null;
      titleInput.current?.focus();
    } else onClose();
  };
  const patchFile = (id: string, patch: Partial<QueuedFile>) => {
    setQueue((previous) => previous.map((item) => (item.id === id ? { ...item, ...patch } : item)));
  };
  /** One upload against the created task; a failure keeps the file queued with its own retry. */
  const uploadOne = async (id: string, taskKey: string): Promise<boolean> => {
    const item = queueRef.current.find((queued) => queued.id === id);
    if (!item || !upload) return true;
    patchFile(id, { status: 'uploading', error: undefined });
    try {
      await upload(item.file, taskKey);
      setQueue((previous) => previous.filter((queued) => queued.id !== id));
      return true;
    } catch (error) {
      patchFile(id, { status: 'failed', error: toApiError(error).message });
      return false;
    }
  };
  const retryFile = async (id: string) => {
    const taskKey = createdKeyRef.current;
    if (!taskKey) return;
    const ok = await uploadOne(id, taskKey);
    if (ok && queueRef.current.every((queued) => queued.id === id)) finish();
  };
  const addFiles = (files: Iterable<File>) => {
    const added: QueuedFile[] = [];
    const rejected: string[] = [];
    for (const file of files) {
      if (file.size > MAX_ATTACHMENT_BYTES) rejected.push(file.name);
      else added.push({ id: crypto.randomUUID(), file, status: 'queued' });
    }
    setAttachNote(
      rejected.length ? `${rejected.join(', ')} exceeds the 100 MB attachment limit.` : '',
    );
    if (added.length) setQueue((previous) => [...previous, ...added]);
  };

  const create = async (markdown?: string, replay = false) => {
    if (disabled || inFlight.current || createdKeyRef.current) return;
    const currentDescription = markdown ?? flushDescription();
    const fieldErrors: Record<string, string> = {};
    const currentTitle = titleRef.current;
    if (!currentTitle.trim()) fieldErrors['/title'] = 'Title is required.';
    else if (Array.from(currentTitle.trim()).length > 255)
      fieldErrors['/title'] = 'Use at most 255 characters.';
    if (!replay && Object.keys(fieldErrors).length) {
      setErrors(fieldErrors);
      requestAnimationFrame(() =>
        document.querySelector<HTMLElement>('[data-new-task-form] [aria-invalid="true"]')?.focus(),
      );
      return;
    }
    const submission =
      replay && retry
        ? retry
        : {
            key: newIdempotencyKey(),
            body: {
              ...prefill,
              title: currentTitle.trim(),
              type: typeKey,
              description_md: currentDescription,
              status,
              mode: status === 'suggested' ? ('suggest' as const) : ('create' as const),
              cancel_reason: status === 'canceled' ? reason : null,
              priority,
              assignee_id: assignee,
              labels: [...labels],
              due_date: due,
              parent,
              visibility,
              principals:
                visibility === 'restricted'
                  ? prefill.principals?.length
                    ? [...prefill.principals]
                    : [viewer.id]
                  : [],
              custom: Object.fromEntries(
                Object.entries(custom).filter(([key]) =>
                  type?.fields.some((f) => f.key === key && !f.archived_at),
                ),
              ),
            },
          };
    inFlight.current = true;
    setPending(true);
    setErrors({});
    setFailure('');
    try {
      const created = await onCreate(submission.body, submission.key);
      setRetry(null);
      submittedTitle.current = submission.body.title;
      if (created && upload && queueRef.current.length > 0) {
        createdKeyRef.current = created.key;
        setCreatedKey(created.key);
        let failed = false;
        for (const item of [...queueRef.current]) {
          if (!(await uploadOne(item.id, created.key))) failed = true;
        }
        if (failed) return;
      }
      finish();
    } catch (error) {
      const api = toApiError(error);
      const pointerErrors: Record<string, string> = {};
      const hidden: string[] = [];
      for (const field of api.problem?.errors ?? []) {
        if (!field.pointer) continue;
        const message = field.message ?? 'The value is invalid.';
        pointerErrors[field.pointer] = message;
        if (!VISIBLE_POINTERS.includes(field.pointer)) hidden.push(message);
      }
      setErrors(pointerErrors);
      setFailure([api.problem?.detail ?? api.message, ...hidden].join(' '));
      setRetry(api.retryable ? submission : null);
    } finally {
      inFlight.current = false;
      setPending(false);
    }
  };

  // The workspace project from the switcher (mockup `.nt-proj`); nothing while it is unknown.
  const workspaceProject = useCurrentProject();
  const fileInput = useRef<HTMLInputElement>(null);
  const locked = disabled || pending || createdKey !== null;

  return (
    <Dialog
      open
      onOpenChange={(open) => {
        if (!open) onClose();
      }}
    >
      <DialogContent
        initialFocus={titleInput}
        className={
          expanded
            ? '@min-[600px]:w-[min(55rem,calc(100%-2rem))]'
            : '@min-[600px]:w-[min(40rem,calc(100%-2rem))]'
        }
      >
        <DialogHeader className="flex-row items-center gap-1.5 px-4 pt-3 pr-20">
          {workspaceProject && (
            <>
              <span className="max-w-40 truncate rounded-sm bg-sunken px-1.5 py-0.5 text-xs text-fg-2">
                {workspaceProject.name}
              </span>
              <Icon icon={ChevronRight} size={12} className="shrink-0 text-fg-3" />
            </>
          )}
          <DialogTitle className="text-md font-medium">New task</DialogTitle>
        </DialogHeader>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={expanded ? 'Collapse window' : 'Expand window'}
          aria-pressed={expanded}
          className="absolute top-3 right-11 hidden @min-[600px]:inline-flex"
          onClick={() => {
            setExpanded((current) => !current);
          }}
        >
          <Icon icon={expanded ? Minimize2 : Maximize2} size={14} />
        </Button>
        <form
          ref={formRef}
          data-new-task-form
          noValidate
          onSubmit={(event) => {
            event.preventDefault();
            void create();
          }}
        >
          <DialogBody className="gap-3 px-4 py-3">
            <fieldset
              disabled={disabled}
              title={disabledReason ?? undefined}
              className="flex min-w-0 flex-col gap-3"
            >
              <legend className="sr-only">Task details</legend>
              <div className="flex min-w-0 flex-col gap-1">
                <input
                  ref={titleInput}
                  id={`${id}-title`}
                  required
                  maxLength={255}
                  aria-label="Title"
                  placeholder="Task title"
                  value={title}
                  aria-invalid={Boolean(errors['/title'])}
                  aria-describedby={errors['/title'] ? `${id}-title-error` : undefined}
                  className="h-9 w-full border-0 bg-transparent p-0 text-xl font-semibold text-fg outline-none placeholder:text-fg-3"
                  onChange={(e) => {
                    setTitle(e.target.value);
                  }}
                />
                <FieldError id={`${id}-title-error`} error={errors['/title']} />
                {parent && (
                  <p className="text-sm text-fg-2">
                    Sub-task of <span className="font-mono">{parent}</span>
                  </p>
                )}
              </div>
              <div
                ref={descriptionEditor}
                className="flex min-h-24 flex-col [&_[contenteditable]]:min-h-24!"
              >
                <Suspense
                  fallback={
                    <div
                      role="status"
                      aria-label="Loading description editor"
                      className="h-24 animate-pulse rounded-md bg-sunken motion-reduce:animate-none"
                    />
                  }
                >
                  <RichTextEditor
                    preset="description"
                    chrome="floating"
                    value={description}
                    onChange={changeDescription}
                    onSubmit={(markdown) => {
                      changeDescription(markdown);
                      void create(markdown);
                    }}
                    services={services}
                    ariaLabel="Description"
                    placeholder="Add a description…"
                    readOnly={disabled}
                  />
                </Suspense>
                <FieldError error={errors['/description_md']} />
              </div>
              <NewTaskPills
                status={status}
                onStatus={setStatus}
                priority={priority}
                onPriority={setPriority}
                assignee={assignee}
                onAssignee={setAssignee}
                viewer={viewer}
                seen={seen}
                zone={zone}
                typeKey={typeKey}
                types={types}
                onType={(next) => {
                  setTypeKey(next);
                  const nextType = types.find((t) => t.key === next);
                  setCustom((previous) =>
                    Object.fromEntries(
                      Object.entries(previous).filter(([key]) =>
                        nextType?.fields.some((f) => f.key === key),
                      ),
                    ),
                  );
                }}
                catalog={catalog}
                tags={labels}
                onTags={setLabels}
                due={due}
                onDue={setDue}
                errors={errors}
              />
            </fieldset>
            <AttachmentChips
              files={queue}
              disabled={disabled || pending}
              onRemove={(removed) => {
                setQueue((previous) => previous.filter((item) => item.id !== removed));
              }}
              onRetry={(retried) => {
                void retryFile(retried);
              }}
            />
            {attachNote && (
              <p role="alert" className="text-sm text-bad-ink">
                {attachNote}
              </p>
            )}
            {createdKey && queue.length > 0 && !pending && (
              <p role="status" className="text-sm text-fg-2">
                The task was created, but some files did not upload. Retry them or close the window.
              </p>
            )}
            {disabledReason && (
              <p role="status" className="text-sm text-fg-2">
                {disabledReason}
              </p>
            )}
            {failure && (
              <div role="alert" className="space-y-2 text-sm text-bad-ink">
                <p>{failure}</p>
                {retry && (
                  <Button
                    disabled={disabled || pending}
                    onClick={() => {
                      void create(undefined, true);
                    }}
                  >
                    Retry creation
                  </Button>
                )}
              </div>
            )}
          </DialogBody>
          <DialogFooter className="items-center justify-start gap-3 px-4 pt-2.5 pb-3">
            {upload ? (
              <>
                <input
                  ref={fileInput}
                  type="file"
                  multiple
                  tabIndex={-1}
                  aria-label="Choose files"
                  className="sr-only"
                  onChange={(event) => {
                    addFiles(event.target.files ?? []);
                    event.target.value = '';
                  }}
                />
                <Button
                  variant="ghost"
                  size="icon-sm"
                  aria-label="Attach files"
                  title="Attach files"
                  disabled={locked}
                  onClick={() => {
                    fileInput.current?.click();
                  }}
                >
                  <Icon icon={Paperclip} size={14} />
                </Button>
              </>
            ) : null}
            <label className="inline-flex items-center gap-2 text-sm text-fg-2">
              <input
                type="checkbox"
                className="size-4 accent-primary focus-visible:outline-2 focus-visible:outline-accent"
                checked={createMore}
                onChange={(e) => {
                  setCreateMore(e.target.checked);
                }}
              />
              Create more
            </label>
            <span className="ml-auto text-xs text-fg-3">⌘↵</span>
            {createdKey ? (
              <Button variant="primary" disabled={pending} onClick={onClose}>
                Done
              </Button>
            ) : (
              <Button
                type="submit"
                variant="primary"
                disabled={disabled || pending}
                title={disabledReason ?? undefined}
              >
                {pending ? 'Creating…' : 'Create task'}
              </Button>
            )}
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}

function FieldError({ id, error }: { id?: string | undefined; error?: string | undefined }) {
  return error ? (
    <p id={id} role="alert" className="text-sm text-bad-ink">
      {error}
    </p>
  ) : null;
}
