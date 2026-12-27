import { newIdempotencyKey } from '@wrapt/api-client/query';
import { Button, Icon } from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useRouter } from '@tanstack/react-router';
import { Check, CornerDownLeft, Paperclip } from 'lucide-react';
import { useEffect, useId, useLayoutEffect, useRef, useState, type DragEvent } from 'react';
import {
  DictationButton,
  DictationGhost,
  useCurrentUser,
  useDictation,
  usePluginEnabled,
  useRefPicker,
  useShortcut,
} from '@/shell/sdk';
import { optionsQuery, threadQuery } from '../api';
import {
  agentName,
  capacityLine,
  isRunnerQueueReason,
  queueReasonPoolLink,
  queueReasonText,
} from '../format';
import { GUEST_OUTDATED, planUnavailable, threadPlace } from '../model-controls';
import { PlanFirstTag } from '../new-thread/PlanFirstTag';
import { reportFailure } from '../hooks/use-thread-actions';
import { useNoWorkingAccount } from '../slot-data';
import { canParticipate } from '../permissions';
import { interruptThread, resumeThread, sendMessage } from '../requests';
import { AttachmentChips } from '../attachments/AttachmentChips';
import { attachDisabledReason, useAttachments } from '../attachments/use-attachments';
import { missingCredentialsText } from './credentials';
import { ContextRing, PlusMenu, StopIcon, type PlusItem } from './composer-parts';
import { FollowModelChip } from './FollowModelChip';
import { PermissionChip } from './PermissionChip';
import { usePresence } from './use-presence';
import type { Thread } from '../types';

const MAX_HEIGHT = 140;
const sendClass = 'ml-1 grid size-8 flex-none place-items-center rounded-[9px]';
/** An entity key in `[[…]]`: the server's alphabet (`chat.rs` `ref_ok`); other brackets are text. */
const REF_TOKEN = /\[\[([A-Za-z0-9_:/-]{1,100})\]\]/g;

/** The `[[REF]]` tokens of a message, once each: they travel as `refs`. */
export function refsOf(text: string): string[] {
  return [...new Set([...text.matchAll(REF_TOKEN)].map((m) => m[1] ?? ''))].filter(Boolean);
}

/** Fits the box to its text, up to `MAX_HEIGHT`. */
function grow(el: HTMLTextAreaElement): void {
  el.style.height = 'auto';
  if (el.scrollHeight > 0) el.style.height = `${String(Math.min(el.scrollHeight, MAX_HEIGHT))}px`;
}

/** What stays in the box once `sent` went out: text typed meanwhile is kept, never erased. */
export function withoutSent(current: string, sent: string): string {
  if (current.trim() === sent) return '';
  return current.startsWith(sent) ? current.slice(sent.length) : current;
}

/**
 * Why a queued thread waits (D16.2): the sentence for `Thread.queue_reason`, and for administrators
 * the link to the pool ("Review the account pool"). Nothing when the server gave no reason.
 */
function QueueLine({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const router = useRouter();
  const none = useNoWorkingAccount(thread.agent);
  const reason = thread.queue_reason;
  // A runner reason is the strip under the thread header (RunnerQueueStrip).
  if (thread.status !== 'queued' || !reason || isRunnerQueueReason(reason)) return null;
  const href = queueReasonPoolLink(reason);
  const text = (
    <p role="status" className="min-w-0 flex-1 text-sm text-fg-3">
      {queueReasonText(reason, thread.agent, thread.queue_runner, none)}
      {viewer.role === 'admin' && href !== null ? (
        <>
          {' '}
          <a
            href={href}
            onClick={(event) => {
              // Keep the single-page navigation; the Admin route is outside this module's tree.
              if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
              event.preventDefault();
              router.history.push(href);
            }}
            className="text-accent-ink underline underline-offset-2"
          >
            Review the account pool
          </a>
        </>
      ) : null}
    </p>
  );
  return text;
}

const CONNECTIONS_HREF = '/settings/connections';

/** The owner lacks credentials the thread's tools use: the thread runs without them. */
function CredentialLine({ thread }: { thread: Thread }) {
  const router = useRouter();
  const missing = thread.credentials_missing ?? [];
  if (missing.length === 0) return null;
  return (
    <p className="text-sm text-fg-3">
      {missingCredentialsText(missing.map((c) => c.label))} Add your key in{' '}
      <a
        href={CONNECTIONS_HREF}
        onClick={(event) => {
          if (event.metaKey || event.ctrlKey || event.shiftKey || event.button !== 0) return;
          event.preventDefault();
          router.history.push(CONNECTIONS_HREF);
        }}
        className="text-accent-ink underline underline-offset-2"
      >
        Settings, My connections
      </a>
      .
    </p>
  );
}

/**
 * The composer (THR-FR-21, 22, 52, 83, 101, 102): Enter and ⌘↵ send, Shift+Enter breaks the line,
 * `[[` picks a ref. While a turn runs a message is still posted normally (the server queues it);
 * *Send now* interrupts first and *Stop* (⌘.) interrupts without sending.
 */
export function Composer({
  thread,
  onQueuedByConsole,
}: {
  thread: Thread;
  /** The server held the message back because the console has the agent (`queued: true`). */
  onQueuedByConsole?: (seq: number) => void;
}) {
  const viewer = useCurrentUser();
  const queryClient = useQueryClient();
  const meetings = usePluginEnabled('meetings');
  const { key } = thread;
  const [text, setText] = useState('');
  const [busy, setBusy] = useState(false);
  /** *Plan first* for the next message (TC5); off again once a message went out with it. */
  const [plan, setPlan] = useState(false);
  const options = useQuery(optionsQuery()).data;
  const planBlock =
    thread.kind === 'loop_run'
      ? 'Not available on a loop run'
      : thread.plan_mode === false
        ? GUEST_OUTDATED
        : planUnavailable(options, thread.agent, thread.model, threadPlace(thread));
  const planOn = plan && planBlock === undefined;
  /** A message waiting for a suspended thread to wake up. */
  const [waitingRaw, setWaiting] = useState<{ text: string; attachments: string[] } | undefined>();
  const waiting = thread.status === 'failed' ? undefined : waitingRaw;
  const [caret, setCaret] = useState(0);
  const area = useRef<HTMLTextAreaElement>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const attach = useAttachments(key);
  const [dragging, setDragging] = useState(false);
  const [dropNotice, setDropNotice] = useState<string | undefined>();
  const readyHint = useId();
  // `grow` runs on typing only; an emptied box (after a send) goes back to one line.
  useLayoutEffect(() => {
    if (text === '' && area.current) area.current.style.height = 'auto';
  }, [text]);
  const participates = canParticipate(thread, viewer);
  const running = thread.status === 'running';
  const version = (): number =>
    queryClient.getQueryData<Thread>(threadQuery(key).queryKey)?.version ?? thread.version;

  const ping = usePresence(key);

  // While the machine is not ready the box is disabled and says nothing on screen; the textarea's
  // accessible description explains it (D12).
  const notReady =
    thread.status === 'queued' || thread.status === 'provisioning' || thread.status === 'resuming';
  const unavailable =
    thread.status === 'failed' ? 'This thread failed. Retry it to continue.' : undefined;
  const disabled = notReady || unavailable !== undefined || waiting !== undefined;

  /**
   * Dictated words are not a `[[` query until the person types again (ADR-0127, decision 5), so
   * nothing still being recognised reaches the search.
   */
  const [dictated, setDictated] = useState(false);
  // Dictation (TC11, ADR-0127): on the device only, off whenever the box is or is gone.
  const dictation = useDictation({
    textarea: area,
    value: text,
    disabled: disabled || thread.status === 'done' || !participates,
    onChange: (next, at) => {
      setText(next);
      setCaret(at);
      setDictated(true);
      ping();
    },
  });
  // Dictated words grow the box as typed ones do.
  useLayoutEffect(() => {
    if (dictation.listening && area.current) grow(area.current);
  }, [text, dictation.listening]);

  /** Resolves to whether the message was posted; a failure is reported and returns false. */
  const deliver = async (
    body: string,
    interrupt: boolean,
    files: readonly string[],
  ): Promise<boolean> => {
    setBusy(true);
    try {
      const posted = await sendMessage(
        key,
        {
          text: body,
          ...(refsOf(body).length > 0 ? { refs: refsOf(body) } : {}),
          ...(interrupt ? { interrupt: true } : {}),
          ...(planOn ? { plan: true } : {}),
          ...(files.length > 0 ? { attachments: [...files] } : {}),
        },
        newIdempotencyKey(),
      );
      if (posted.queued) onQueuedByConsole?.(posted.seq);
      if (planOn) setPlan(false);
      setText((current) => withoutSent(current, body));
      // Only the files this message carried: a file added while it was sent stays for the next.
      if (files.length > 0) attach.discard(files);
      void queryClient.invalidateQueries({ queryKey: threadQuery(key).queryKey });
      return true;
    } catch (error) {
      reportFailure('Could not send the message', error);
      return false;
    } finally {
      setBusy(false);
    }
  };

  // A suspended thread is resumed first (THR-FR-102); the message goes out when it is awake.
  const flushing = useRef(false);
  const awake = thread.status === 'idle' || thread.status === 'running';
  useEffect(() => {
    if (!waiting || !awake || flushing.current) return;
    flushing.current = true;
    const pending = waiting.text;
    void deliver(pending, false, waiting.attachments).then((posted) => {
      flushing.current = false;
      setWaiting(undefined);
      // The resume cleared the box; a failed send gives the text back for another try.
      if (!posted) setText((current) => (current === '' ? pending : `${pending}\n${current}`));
    });
    // `deliver` closes over the thread key only.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [waiting, awake]);

  const submit = (interrupt = false): void => {
    const body = text.trim();
    if (body === '' || busy || waiting || attach.blocked) return;
    // Sending ends dictation; words still being recognised are dropped, not added to the next one.
    dictation.cancel();
    ping();
    if (thread.status === 'suspended') {
      setBusy(true);
      resumeThread(key, version(), newIdempotencyKey())
        .then(() => {
          setWaiting({ text: body, attachments: attach.fileIds });
          setText((current) => withoutSent(current, body));
        })
        .catch((error: unknown) => {
          reportFailure('Could not resume the thread', error);
        })
        .finally(() => {
          setBusy(false);
        });
      return;
    }
    void deliver(body, interrupt, attach.fileIds);
  };

  const stop = (): void => {
    interruptThread(key, newIdempotencyKey()).catch((error: unknown) => {
      reportFailure('Could not stop the turn', error);
    });
  };
  useShortcut({
    id: 'threads.stop',
    keys: 'mod+.',
    scope: 'list:threads',
    group: 'Threads',
    label: 'Stop the agent’s turn',
    when: () => running && participates,
    run: (event) => {
      event.preventDefault();
      stop();
    },
  });

  // The `[[` picker: the text before the caret, `[[` and what follows it, searched through the shell.
  const refs = useRefPicker(area, text, caret, setText, setCaret, dictation.listening || dictated);

  const name = agentName(thread.agent);
  if (thread.status === 'done')
    return (
      <div className="flex flex-col gap-2 border-t border-line px-4.5 pt-3 pb-3.5">
        <p className="flex items-center gap-1.5 text-md text-fg-3">
          <Icon icon={Check} size={13} />
          {thread.result ?? 'Finished'}. The VM was released; start a new thread to continue.
        </p>
      </div>
    );
  if (!participates)
    return (
      <div className="flex flex-col gap-2 border-t border-line px-4.5 pt-3 pb-3.5 text-md text-fg-3">
        <QueueLine thread={thread} />
        <p>
          You are a viewer of this thread. Ask the owner to make you a collaborator to send
          messages.
        </p>
      </div>
    );

  const empty = text.trim() === '';
  const attachReason = attachDisabledReason(thread.sandbox);
  const canAttach = thread.kind !== 'loop_run';
  const attachBlocked = disabled || attachReason !== undefined;
  const plusItems: PlusItem[] = [
    ...(canAttach
      ? [
          {
            id: 'attach',
            label: 'Attach files',
            icon: Paperclip,
            disabled: attachBlocked,
            reason: attachReason,
            onSelect: () => {
              fileInput.current?.click();
            },
          },
        ]
      : []),
  ];
  const addFiles = (files: readonly File[]): void => {
    if (files.length === 0) return;
    setDropNotice(undefined);
    attach.add(files);
  };
  const failed = attach.items.some((i) => i.status === 'failed');
  const droppable = canAttach && !disabled;
  const onDragOver = (event: DragEvent): void => {
    if (!droppable || !event.dataTransfer.types.includes('Files')) return;
    event.preventDefault();
    setDragging(attachReason === undefined);
  };
  const onDrop = (event: DragEvent): void => {
    if (!droppable || event.dataTransfer.files.length === 0) return;
    event.preventDefault();
    setDragging(false);
    if (attachReason !== undefined) {
      setDropNotice(attachReason);
      return;
    }
    addFiles([...event.dataTransfer.files]);
  };

  return (
    <div className="flex flex-col gap-2 border-t border-line px-4.5 pt-3 pb-3.5">
      {capacityLine(thread) ? (
        <p role="status" className="text-sm text-fg-3">
          {capacityLine(thread)}
        </p>
      ) : null}
      <QueueLine thread={thread} />
      <CredentialLine thread={thread} />
      {unavailable ? <p className="text-sm text-fg-3">{unavailable}</p> : null}
      {(attach.message ?? dropNotice) ? (
        <p role="alert" className="text-sm text-bad-ink">
          {attach.message ?? dropNotice}
        </p>
      ) : null}
      {failed ? (
        <p role="status" className="text-sm text-bad-ink">
          A file did not upload. Retry or remove it to send.
        </p>
      ) : null}
      {thread.status === 'suspended' && !waiting ? (
        <p className="text-sm text-fg-3">Suspended. Sending a message resumes it.</p>
      ) : null}
      {waiting ? (
        <p role="status" className="text-sm text-fg-3">
          Resuming the thread. Your message will be sent when it is ready.
        </p>
      ) : null}
      {thread.driver === 'console' ? (
        <p className="text-sm text-fg-3">
          Console has the agent; your message will be sent when it is idle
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
          className="relative rounded-[14px] border border-line-2 bg-surface shadow-[0_1px_2px_rgb(0_0_0/0.04)] focus-within:border-fg-3 data-dragging:border-accent-ink data-dragging:ring-1 data-dragging:ring-accent-ink"
          onDragOver={onDragOver}
          onDragLeave={(event) => {
            if (!event.currentTarget.contains(event.relatedTarget as Node | null))
              setDragging(false);
          }}
          onDrop={onDrop}
        >
          {/* While a suspended thread wakes up, its message already holds these files' ids. */}
          <AttachmentChips
            items={attach.items}
            onRemove={waiting ? undefined : attach.remove}
            onRetry={attach.retry}
          />
          {planOn ? (
            <div className="flex flex-wrap gap-1.5 px-3 pt-2.5">
              <PlanFirstTag
                onOff={() => {
                  setPlan(false);
                }}
              />
            </div>
          ) : null}
          {notReady ? (
            <span id={readyHint} hidden>
              Available when the machine is ready
            </span>
          ) : null}
          <textarea
            ref={area}
            rows={1}
            {...refs.aria}
            aria-label={`Message ${name}`}
            placeholder={`Ask for a follow-up. [[ to mention a task, note, ${meetings ? 'meeting ' : ''}or company`}
            value={text}
            disabled={disabled}
            aria-describedby={notReady ? readyHint : undefined}
            className="block max-h-35 min-h-11 w-full resize-none bg-transparent px-4 pt-3 pb-1 leading-normal outline-none"
            onChange={(event) => {
              setText(event.target.value);
              setCaret(event.target.selectionStart);
              setDictated(false);
              grow(event.target);
              ping();
            }}
            onKeyDown={(event) => {
              if (event.nativeEvent.isComposing) return;
              if (refs.onKeyDown(event)) return;
              if (event.key === 'Enter' && !event.shiftKey) {
                event.preventDefault();
                submit();
              }
            }}
          />
          <DictationGhost dictation={dictation} value={text} textarea={area} />
          <div className="flex items-center gap-0.5 px-2 pt-1 pb-2">
            <PlusMenu items={plusItems} plan={planOn} planBlock={planBlock} onPlan={setPlan} />
            <FollowModelChip thread={thread} />
            <span className="flex-1" />
            <PermissionChip thread={thread} />
            <ContextRing usage={thread.context_usage} />
            <DictationButton dictation={dictation} disabled={disabled} />
            {running && !empty ? (
              <Button
                size="sm"
                className="flex-none"
                disabled={busy}
                onClick={() => {
                  submit(true);
                }}
              >
                Send now
              </Button>
            ) : null}
            {running && empty ? (
              <button
                type="button"
                aria-label="Stop"
                title="Stop the agent (⌘.)"
                className={`${sendClass} bg-primary text-on-primary hover:bg-primary-hover`}
                onClick={stop}
              >
                <StopIcon />
              </button>
            ) : (
              <button
                type="button"
                aria-label="Send"
                title="Send (Enter)"
                disabled={disabled || empty || busy || attach.blocked}
                className={`${sendClass} bg-primary text-on-primary hover:bg-primary-hover disabled:cursor-default disabled:bg-line-2 disabled:text-surface`}
                onClick={() => {
                  submit();
                }}
              >
                <Icon icon={CornerDownLeft} size={16} />
              </button>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
