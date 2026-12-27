import { newIdempotencyKey, toApiError } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { useCallback, useLayoutEffect, useRef, useState } from 'react';
import {
  guardedMutationFn,
  useCurrentProject,
  useOpenInProject,
  usePhoneLayout,
} from '@/shell/sdk';
import { invalidateThreadCreated } from '../admin/invalidation';
import { errorDetail, problemReason } from '../errors';
import { fieldErrors } from '../form-errors';
import { queueReasonText } from '../format';
import { createThread } from '../requests';
import { runnerWaitText } from '../runner-state';
import { useNoWorkingAccount } from '../slot-data';
import type { CreateThread, Thread, ThreadOptions } from '../types';
import {
  draftAgent,
  draftPreview,
  draftRunner,
  homeBody,
  homePicks,
  needsRunner,
  PICK_RUNNER,
  stickyPicks,
  useNewThreadDraft,
  type DraftPatch,
  type DraftProps,
  type HomeBox,
  type NewThreadDraft,
  type ProjectOption,
} from '../new-thread/draft';
import { refusalIsStored } from '../new-thread/pane-helpers';

/** The chips a launch box can show, and the request fields each one owns (plan E16). */
export type LaunchChip = 'model' | 'machine' | 'permission';
const CHIP_OF: Readonly<Record<string, LaunchChip>> = {
  agent: 'model',
  model: 'model',
  effort: 'model',
  fast: 'model',
  runner: 'machine',
  size: 'machine',
  autonomy: 'permission',
};
/** Fields the box itself shows: their refusal needs no trip to Threads. */
const BOX_FIELDS: ReadonlySet<string> = new Set(['message', 'task', 'context', 'title']);

/** What a refused send says under the box; `openInThreads` when it names a field the box hides. */
export interface LaunchFailure {
  messages: readonly string[];
  openInThreads: boolean;
}

export interface ThreadLaunchOptions {
  options: ThreadOptions;
  /** What the box holds now. */
  box: HomeBox;
  /** The chips the box shows; a refusal of another chip's field is said under the box. */
  chips: readonly LaunchChip[];
  onStarted: (thread: Thread) => void;
  /** The slug of the project the thread starts in; without one, the current project. */
  inProject?: string | undefined;
  /**
   * The box is still there after a start (a task's agent box), so the next send is another thread
   * even with the same text: a confirmed start forgets its idempotency key. Home leaves the page.
   */
  stays?: boolean;
}

export interface ThreadLaunch {
  /** The options entry of the project the thread starts in: its repositories and default runner. */
  project: ProjectOption | undefined;
  /** The draft, setter, options and error of one chip. */
  chip: (target: LaunchChip) => DraftProps;
  machineOpen: boolean;
  setMachineOpen: (open: boolean) => void;
  failure: LaunchFailure | null;
  /** Why the thread would wait (THR-FR-124), or `null`. */
  note: string | null;
  /** Whether there is something to send. */
  ready: boolean;
  pending: boolean;
  /** A stable function that sends the latest box and picks. */
  send: () => void;
  /** Carries the text and the task to the Threads composer, then opens it. */
  openInThreads: () => void;
}

/**
 * Starting a thread from a box outside Threads (plan E16): Home's *Start a thread* and a task's
 * agent box. The Model, Machine and Permission picks are the box's own, seeded once from the
 * Threads composer's sticky ones; the send builds its request from them and the box (`homeBody`).
 * After a send only the sticky picks are written back to the composer's draft.
 */
export function useThreadLaunch({
  options,
  box,
  chips,
  onStarted,
  inProject,
  stays = false,
}: ThreadLaunchOptions): ThreadLaunch {
  const openInProject = useOpenInProject();
  const phone = usePhoneLayout();
  const current = useCurrentProject()?.slug;
  const projectSlug = inProject ?? current;
  const shared = useNewThreadDraft(projectSlug);
  const project: ProjectOption | undefined =
    projectSlug === undefined
      ? undefined
      : (options.projects as ProjectOption[]).find((p) => p.slug === projectSlug);
  // The box's own picks, seeded once from the Threads composer's sticky ones (plan E16).
  const [picks, setPicks] = useState<NewThreadDraft>(() => homePicks(shared.draft));
  const change = (patch: DraftPatch): void => {
    setPicks((previous) => ({ ...previous, ...patch }));
  };
  const [errors, setErrors] = useState<Partial<Record<LaunchChip, string>>>({});
  const [failure, setFailure] = useState<LaunchFailure | null>(null);
  const [machineOpen, setMachineOpen] = useState(false);
  /** One idempotency key per payload: a double send reuses it, an edited payload gets a new one. */
  const attempt = useRef<{ key: string; payload: string } | null>(null);
  const body = homeBody(picks, box, { options, project, projectSlug });

  const send = useMutation<Thread, Error, { body: CreateThread; key: string }>({
    mutationFn: guardedMutationFn(({ body: request, key }: { body: CreateThread; key: string }) =>
      createThread(request, key),
    ),
    retry: false,
    onSuccess: (thread) => {
      void invalidateThreadCreated();
      // Only the sticky picks go back; the composer's unsent text and task stay (never `reset()`).
      // The composer holds one project's draft: a start in another one leaves it alone.
      if (projectSlug === current) shared.change(stickyPicks(picks));
      if (stays) attempt.current = null;
      onStarted(thread);
    },
    onError: (error) => {
      if (refusalIsStored(error)) attempt.current = null;
      const reason = problemReason(error);
      if (reason === 'agent_unavailable' || reason === 'agents_frozen') {
        setFailure({
          messages: [errorDetail(error, 'Agents cannot be started now.')],
          openInThreads: false,
        });
        return;
      }
      if (toApiError(error).status === 422) {
        const named: Partial<Record<LaunchChip, string>> = {};
        const inBox: string[] = [];
        const hidden: string[] = [];
        for (const [pointer, message] of Object.entries(fieldErrors(error))) {
          const field = pointer.split('/')[0] ?? pointer;
          const chip = CHIP_OF[field];
          if (chip && chips.includes(chip)) named[chip] ??= message;
          else if (BOX_FIELDS.has(field)) inBox.push(message);
          else hidden.push(message);
        }
        setErrors(named);
        if (inBox.length > 0 || hidden.length > 0) {
          setFailure({ messages: [...inBox, ...hidden], openInThreads: hidden.length > 0 });
          return;
        }
        if (Object.keys(named).length > 0) return;
      }
      setFailure({
        messages: [errorDetail(error, 'Could not start the thread.')],
        openInThreads: false,
      });
    },
  });

  const submit = (): void => {
    if (send.isPending || body === null) return;
    setFailure(null);
    // No runner chosen where one must be: nothing is sent; the machine chip opens and asks.
    if (needsRunner(picks, options, project)) {
      setErrors({ machine: PICK_RUNNER });
      setMachineOpen(true);
      return;
    }
    setErrors({});
    const payload = JSON.stringify(body);
    if (attempt.current?.payload !== payload)
      attempt.current = { key: newIdempotencyKey(), payload };
    send.mutate({ body, key: attempt.current.key });
  };

  // The box gets a stable send that runs the latest closure.
  const latest = useRef(submit);
  useLayoutEffect(() => {
    latest.current = submit;
  });
  const stableSend = useCallback(() => {
    latest.current();
  }, []);

  // *Open in Threads* carries the text and the task to the composer, then opens it.
  const carry = useRef(box);
  useLayoutEffect(() => {
    carry.current = box;
  });
  const openInThreads = useCallback(() => {
    shared.change({
      text: carry.current.text.trim(),
      ...(carry.current.task ? { task: carry.current.task } : {}),
    });
    // As `useNewThread`: the composer is a step of its own on a phone. A desktop gets no `new`, which
    // would be taken off by a redirect before the other project is the current one.
    openInProject(projectSlug, phone ? '/threads?new=1' : '/threads');
    // Both are new functions each render; the stores behind them are the same.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [projectSlug, phone]);

  // Why the thread would wait (THR-FR-124): the server's reason, else the runner's own state.
  const agent = draftAgent(picks, options, project);
  const none = useNoWorkingAccount(agent);
  // The model's own line first, as the Threads composer (`draftPreview`): a model on this computer
  // needs no account (OS5d-1 D3), so OpenCode's line about its API keys is not its line.
  const preview = draftPreview(picks, options, project);
  const runner = draftRunner(picks, options, project);
  const note = preview?.would_queue
    ? preview.reason
      ? queueReasonText(preview.reason, agent, null, none)
      : preview.message
    : runner
      ? runnerWaitText(runner)
      : null;
  // "Pick a runner." stays only while no runner is chosen.
  const picked = errors.machine === PICK_RUNNER && !needsRunner(picks, options, project);
  return {
    project,
    chip: (target) => ({
      draft: picks,
      change,
      options,
      project,
      error: target === 'machine' && picked ? undefined : errors[target],
    }),
    machineOpen,
    setMachineOpen,
    failure,
    note,
    ready: body !== null,
    pending: send.isPending,
    send: stableSend,
    openInThreads,
  };
}
