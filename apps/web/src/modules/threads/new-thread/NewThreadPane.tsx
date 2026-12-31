import { toApiError } from '@wrapt/api-client/query';
import { Icon } from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { useNavigate } from '@tanstack/react-router';
import { CornerDownLeft, Info, ListChecks, X } from 'lucide-react';
import { useEffect, useLayoutEffect, useRef, useState, type DragEvent } from 'react';
import {
  DictationButton,
  DictationGhost,
  guardedMutationFn,
  useCurrentProject,
  useDictation,
  useEntity,
  usePluginEnabled,
  useThings,
  anyOf,
  useRefPicker,
} from '@/shell/sdk';
import { invalidateThreadCreated } from '../admin/invalidation';
import { optionsQuery, threadQuery } from '../api';
import { AttachmentChips } from '../attachments/AttachmentChips';
import { createThreadWithFiles, releaseFirstInput } from '../attachments/start-with-files';
import { useAttachments } from '../attachments/use-attachments';
import { errorDetail, problemReason } from '../errors';
import { queueReasonText } from '../format';
import { useThreadSearch } from '../hooks/use-thread-search';
import { createThread } from '../requests';
import { runnerWaitText } from '../runner-state';
import { useNoWorkingAccount } from '../slot-data';
import type { CreateThread, Thread, ThreadOptions } from '../types';
import { FailureText } from './FailureLine';
import { PlanFirstTag } from './PlanFirstTag';
import { placeErrors, recoveryDraft, refusalIsStored, type Target } from './pane-helpers';
import {
  attemptKey,
  forgetAttempt,
  canSend,
  createBody,
  draftAgent,
  draftPlan,
  draftPreview,
  draftRunner,
  draftUnavailable,
  needsRunner,
  PICK_RUNNER,
  useNewThreadDraft,
  type DraftProps,
  type ProjectOption,
} from './draft';
import {
  BranchChip,
  MachineChip,
  ModelChip,
  NewPermissionChip,
  NewPlusMenu,
  ProjectPickerChip,
} from './chips';

const MAX_HEIGHT = 260;
const sendClass = 'ml-1 grid size-8 flex-none place-items-center rounded-[9px]';
/**
 * Takes `task`, `title` and `from` off the URL once the composer has used them, so a reload or
 * Back does not link them again.
 */
function useStripSearch(): (names: string[]) => void {
  const navigate = useNavigate();
  return (names) => {
    void navigate({
      to: '.',
      search: (previous: Record<string, unknown>) =>
        Object.fromEntries(Object.entries(previous).filter(([name]) => !names.includes(name))),
      replace: true,
    } as never);
  };
}

function TaskTag({
  task,
  onRemove,
}: {
  task: { ref: string; title: string | null };
  /** Absent while the thread holds the message: the task is already linked. */
  onRemove?: (() => void) | undefined;
}) {
  return (
    <span className="inline-flex h-6 max-w-80 items-center gap-1.25 rounded-md bg-sunken pr-1 pl-2 text-xs text-fg-2 shadow-[inset_0_0_0_1px_var(--color-line)]">
      <Icon icon={ListChecks} size={13} className="flex-none" />
      <span className="flex-none font-mono whitespace-nowrap">{task.ref}</span>
      <span className="truncate text-fg">{task.title ?? ''}</span>
      {onRemove ? (
        <button
          type="button"
          aria-label="Remove task"
          onClick={onRemove}
          className="grid size-4.5 place-items-center rounded-sm text-fg-3 hover:bg-hover hover:text-fg"
        >
          <Icon icon={X} size={13} />
        </button>
      ) : null}
    </span>
  );
}

function Composer({ options }: { options: ThreadOptions }) {
  const navigate = useNavigate();
  const search = useThreadSearch();
  const strip = useStripSearch();
  const tasksOn = usePluginEnabled('tasks');
  const things = anyOf(useThings(['tasks', 'notes', 'meetings', 'directory']));
  const current = useCurrentProject();
  const projectSlug = current?.slug;
  const { draft, change, replace, reset } = useNewThreadDraft(projectSlug);
  const project: ProjectOption | undefined = current
    ? (options.projects as ProjectOption[]).find((p) => p.slug === current.slug)
    : undefined;
  const area = useRef<HTMLTextAreaElement>(null);
  const [caret, setCaret] = useState(0);
  const [errors, setErrors] = useState<Partial<Record<Target, string>>>({});
  const [failure, setFailure] = useState<string | null>(null);
  const [machineOpen, setMachineOpen] = useState(false);
  const attach = useAttachments();
  const fileInput = useRef<HTMLInputElement>(null);
  const [dragging, setDragging] = useState(false);
  /**
   * The key of a thread created holding its first message, set as soon as it exists: a failed
   * upload or release then retries the release, never the create. Its message and settings are
   * the server's now, so the box and the chips are locked; only the files can still change.
   */
  const [held, setHeld] = useState<string | null>(null);
  const locked = held !== null;
  /**
   * Dictated words are not a `[[` query until the person types again (ADR-0127, decision 5), so
   * nothing still being recognised reaches the search.
   */
  const [dictated, setDictated] = useState(false);

  useEffect(() => {
    area.current?.focus();
  }, []);

  // `?task=T-n` links that task once.
  const wantsTask = search.task;
  const wantsTitle = search.title;
  useEffect(() => {
    if (wantsTask === undefined) return;
    change({ task: { ref: wantsTask.toUpperCase(), title: wantsTitle ?? null } });
    strip(['task', 'title']);
    // Runs once per link; `change` and `strip` close over stable state.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [wantsTask, wantsTitle]);

  // `?from=TH-n` replaces the draft with that thread's first message and settings once it is read.
  const from = search.from;
  const source = useQuery({ ...threadQuery(from ?? ''), enabled: from !== undefined });
  useEffect(() => {
    if (from === undefined) return;
    if (source.data) replace(recoveryDraft(source.data));
    else if (!source.isError) return;
    strip(['task', 'title', 'from']);
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [from, source.data, source.isError]);

  // The linked task's title, when only its key is known: the task's own read, kept in the draft.
  const task = tasksOn ? draft.task : null;
  const taskRead = useEntity(task ? task.ref : '');
  const readTitle = (taskRead.data as { title?: unknown } | undefined)?.title;
  useEffect(() => {
    if (draft.task && draft.task.title === null && typeof readTitle === 'string')
      change({ task: { ref: draft.task.ref, title: readTitle } });
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [draft.task, readTitle]);

  // Autosize: grows with the text up to 260 px; an emptied box goes back to its three rows.
  useLayoutEffect(() => {
    const el = area.current;
    if (!el) return;
    el.style.height = 'auto';
    if (draft.text !== '' && el.scrollHeight > 0)
      el.style.height = `${String(Math.min(el.scrollHeight, MAX_HEIGHT))}px`;
  }, [draft.text]);

  const done = (key: string): void => {
    void invalidateThreadCreated();
    attach.clear();
    reset();
    void navigate({ to: '/threads/$key', params: { key }, search: {} });
  };
  const send = useMutation<
    { thread: Thread; held: boolean; releaseError?: unknown },
    Error,
    { body: CreateThread; key: string; files: boolean }
  >({
    mutationFn: guardedMutationFn(
      async ({ body, key, files }: { body: CreateThread; key: string; files: boolean }) => {
        if (!files) return { thread: await createThread(body, key), held: false };
        const started = await createThreadWithFiles<Thread>({
          body: body as unknown as { message: string },
          attachments: attach,
          idempotencyKey: key,
          onCreated: (thread) => {
            setHeld(thread.key);
            void invalidateThreadCreated();
          },
        });
        return {
          thread: started.thread,
          held: !started.released,
          releaseError: started.releaseError,
        };
      },
    ),
    retry: false,
    onSuccess: ({ thread, held: stillHeld, releaseError }) => {
      // A file did not upload, or the release failed: the thread holds its first message; stay.
      if (releaseError !== undefined)
        setFailure(errorDetail(releaseError, 'Could not send the message.'));
      if (!stillHeld) done(thread.key);
    },
  });
  // The next send after a failed upload or release: files chosen since (a replacement for a failed
  // one) upload to the held thread first, then the message is released with every file.
  const release = useMutation<boolean, Error, string>({
    mutationFn: guardedMutationFn(async (key: string) => {
      const { fileIds, failures } = await attach.uploadAll(key);
      if (failures.length > 0) return false;
      await releaseFirstInput(key, fileIds);
      return true;
    }),
    retry: false,
    onSuccess: (released, key) => {
      if (released) done(key);
    },
    onError: (error) => {
      setFailure(errorDetail(error, 'Could not send the message.'));
    },
  });

  // Dictation (TC11, ADR-0127): on the device only, off while the thread is being started and
  // while a started thread holds the message (the box is read-only then).
  const dictation = useDictation({
    textarea: area,
    value: draft.text,
    disabled: send.isPending || release.isPending || locked,
    onChange: (text, at) => {
      change({ text });
      setCaret(at);
      setDictated(true);
    },
  });
  const refs = useRefPicker(
    area,
    draft.text,
    caret,
    (text) => {
      change({ text });
    },
    setCaret,
    dictation.listening || dictated,
  );

  // A task-only send is titled after the task (D2): while its read may still name it, wait.
  const titlePending =
    task !== null && task.title === null && draft.text.trim() === '' && taskRead.isLoading;
  const planOn = draftPlan(draft, options, project);
  // An agent the person cannot use where the thread runs is not sent (OS5b-1): the chip reads
  // *Select model* and the line above the box says what to do.
  const unusable = draftUnavailable(draft, options, project);
  const sendable =
    (held !== null || (canSend(draft, tasksOn) && !titlePending && unusable === null)) &&
    !attach.blocked;
  const submit = (): void => {
    if (send.isPending || release.isPending || !sendable) return;
    if (held !== null) {
      setFailure(null);
      release.mutate(held);
      return;
    }
    const body = createBody(draft, { options, project, projectSlug, tasksOn });
    if (body === null) return;
    setFailure(null);
    // No runner chosen where one must be: nothing is sent; the machine chip opens and asks.
    if (needsRunner(draft, options, project)) {
      // Dictation ends with its last words in the box (nothing is sent); a pending install is
      // dropped, so the microphone does not start behind the machine popover.
      if (dictation.listening) dictation.stop();
      else dictation.cancel();
      setErrors({ machine: PICK_RUNNER });
      setMachineOpen(true);
      return;
    }
    // Sending ends dictation; words still being recognised are dropped, not added after the send.
    dictation.cancel();
    setErrors({});
    const files = attach.items.length > 0;
    // A held create is another request than a plain one: its own key, so a replay never mixes them.
    const keyed = files ? ({ ...body, hold_first_input: true } as CreateThread) : body;
    send.mutate(
      { body, key: attemptKey(keyed), files },
      {
        onError: (error) => {
          if (refusalIsStored(error)) forgetAttempt();
          const reason = problemReason(error);
          if (reason === 'agent_unavailable' || reason === 'agents_frozen') {
            setFailure(errorDetail(error, 'Agents cannot be started now.'));
            return;
          }
          const placed = toApiError(error).status === 422 ? placeErrors(error) : {};
          if (Object.keys(placed).length > 0) setErrors(placed);
          else setFailure(errorDetail(error, 'Could not start the thread.'));
        },
      },
    );
  };

  const addFiles = (files: readonly File[]): void => {
    if (files.length === 0) return;
    setErrors((previous) => {
      const next = { ...previous };
      delete next.plus;
      return next;
    });
    attach.add(files);
  };
  const onDragOver = (event: DragEvent): void => {
    if (!event.dataTransfer.types.includes('Files')) return;
    event.preventDefault();
    setDragging(true);
  };
  const onDrop = (event: DragEvent): void => {
    if (event.dataTransfer.files.length === 0) return;
    event.preventDefault();
    setDragging(false);
    addFiles([...event.dataTransfer.files]);
  };
  const failedFiles = attach.items.some((i) => i.status === 'failed');

  // Why the thread would wait (THR-FR-124, D16.2): the server's reason; else the runner's own state.
  const agent = draftAgent(draft, options, project);
  const none = useNoWorkingAccount(agent);
  // The model's own line first, else the agent's for the draft's runner (`draftPreview`).
  const preview = draftPreview(draft, options, project);
  const runner = draftRunner(draft, options, project);
  // An agent that cannot be used is not a queue reason (THR-FR-124 as amended): say what to do.
  const note = unusable
    ? unusable.detail
    : preview?.would_queue
      ? preview.reason
        ? queueReasonText(preview.reason, agent, null, none)
        : preview.message
      : runner
        ? runnerWaitText(runner)
        : null;

  // "Pick a runner." stays only while no runner is chosen.
  const picked = errors.machine === PICK_RUNNER && !needsRunner(draft, options, project);
  const chip = (target?: Exclude<Target, 'line'>): DraftProps => ({
    draft,
    change,
    options,
    project,
    error: target === undefined || (target === 'machine' && picked) ? undefined : errors[target],
  });

  return (
    <div className="w-full max-w-190">
      {note ? (
        <div
          role="status"
          className="mb-2 flex items-start gap-1.75 rounded-lg bg-sunken px-2.5 py-1.75 text-[12.5px] leading-[1.45] text-fg-2"
        >
          <Icon icon={Info} size={13} className="mt-0.5 flex-none" />
          <span>{note}</span>
        </div>
      ) : null}
      {failure ? (
        <p role="alert" className="mb-2 text-md text-bad-ink">
          <FailureText text={failure} />
        </p>
      ) : null}
      {attach.message ? (
        <p role="alert" className="mb-2 text-md text-bad-ink">
          {attach.message}
        </p>
      ) : null}
      {failedFiles ? (
        <p role="status" className="mb-2 text-md text-bad-ink">
          {held !== null
            ? 'Some files did not upload. Retry or remove them, then send.'
            : 'A file cannot be sent. Remove it, then send.'}
        </p>
      ) : locked && !send.isPending && !release.isPending ? (
        <p role="status" className="mb-2 text-md text-fg-2">
          The thread has started and holds this message. Send to release it.
        </p>
      ) : null}
      <div className="relative">
        {refs.list}
        <input
          ref={fileInput}
          type="file"
          multiple
          hidden
          aria-label="Attach files"
          data-testid="attach-input"
          onChange={(event) => {
            addFiles([...(event.target.files ?? [])]);
            event.target.value = '';
          }}
        />
        <div
          data-dragging={dragging || undefined}
          className="rounded-[14px] border border-line-2 bg-surface shadow-[0_1px_2px_rgb(0_0_0/0.04)] focus-within:border-fg-3 data-dragging:border-accent-ink data-dragging:ring-1 data-dragging:ring-accent-ink"
          onDragOver={onDragOver}
          onDragLeave={(event) => {
            if (!event.currentTarget.contains(event.relatedTarget as Node | null))
              setDragging(false);
          }}
          onDrop={onDrop}
        >
          {task || planOn ? (
            <div className="flex flex-wrap gap-1.5 px-3 pt-2.5">
              {task ? (
                <TaskTag
                  task={task}
                  onRemove={
                    locked
                      ? undefined
                      : () => {
                          change({ task: null });
                        }
                  }
                />
              ) : null}
              {planOn ? (
                <PlanFirstTag
                  onOff={
                    locked
                      ? undefined
                      : () => {
                          change({ plan: false });
                        }
                  }
                />
              ) : null}
            </div>
          ) : null}
          <AttachmentChips
            items={attach.items}
            onRemove={attach.remove}
            onRetry={held !== null ? attach.retry : undefined}
          />
          {/* The overlay is placed from the textarea's offset here, so the tag row never shifts it. */}
          <div className="relative">
            <textarea
              ref={area}
              rows={3}
              {...refs.aria}
              aria-label="Message for a new thread"
              readOnly={locked}
              placeholder={
                task
                  ? `Add details for ${task.ref}, or send to start from the task`
                  : `Ask anything. [[ to mention ${things}`
              }
              value={draft.text}
              className="block max-h-65 min-h-13 w-full resize-none bg-transparent px-4 pt-3.5 pb-1 leading-[1.55] outline-none placeholder:text-fg-3"
              onChange={(event) => {
                change({ text: event.target.value });
                setCaret(event.target.selectionStart);
                setDictated(false);
              }}
              onKeyDown={(event) => {
                if (event.nativeEvent.isComposing) return;
                if (refs.onKeyDown(event)) return;
                if (event.key === 'Enter' && !event.shiftKey) {
                  event.preventDefault();
                  if (sendable) submit();
                }
              }}
            />
            <DictationGhost dictation={dictation} value={draft.text} textarea={area} />
          </div>
          <div className="flex items-center gap-0.5 px-2 pt-1 pb-2">
            <NewPlusMenu
              {...chip('plus')}
              attachOnly={locked}
              onAttach={() => {
                fileInput.current?.click();
              }}
            />
            <fieldset disabled={locked} className="contents">
              <ModelChip {...chip('model')} />
            </fieldset>
            <span className="flex-1" />
            <DictationButton
              dictation={dictation}
              disabled={send.isPending || release.isPending || locked}
            />
            <button
              type="button"
              aria-label="Send"
              title="Send (Enter)"
              disabled={!sendable || send.isPending || release.isPending}
              className={`${sendClass} bg-primary text-on-primary hover:bg-primary-hover disabled:cursor-default disabled:bg-line-2 disabled:text-surface`}
              onClick={submit}
            >
              <Icon icon={CornerDownLeft} size={16} />
            </button>
          </div>
        </div>
      </div>
      {errors.line ? (
        <p role="alert" className="mt-1.5 px-1 text-sm text-bad-ink">
          {errors.line}
        </p>
      ) : null}
      <div className="flex flex-wrap items-center gap-0.5 px-1 pt-1.5">
        <fieldset disabled={locked} className="contents">
          <ProjectPickerChip {...chip('project')} />
          <MachineChip {...chip('machine')} open={machineOpen} onOpenChange={setMachineOpen} />
          <BranchChip {...chip('branch')} />
          <span className="flex-1 max-[767px]:hidden" />
          <NewPermissionChip {...chip('permission')} />
        </fieldset>
      </div>
    </div>
  );
}

/**
 * The new-thread composer (threads-composer TC3, mockup `newPane`): an empty column with the
 * composer docked at the bottom. Enter sends (THR-FR-21); the thread starts with the first message
 * and only the settings the person changed. The draft survives navigation for the session.
 */
export function NewThreadPane() {
  const options = useQuery(optionsQuery());
  return (
    <div className="flex min-h-0 flex-1 flex-col items-center justify-end overflow-y-auto px-7 pt-7 pb-3.5 max-[767px]:px-3 max-[767px]:pt-5 max-[767px]:pb-3">
      {options.data ? (
        <Composer options={options.data} />
      ) : (
        <p className="w-full max-w-190 px-1 text-md text-fg-3">
          {options.isError ? 'Could not load the options.' : 'Loading…'}
        </p>
      )}
    </div>
  );
}
