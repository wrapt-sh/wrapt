import { newIdempotencyKey } from '@wrapt/api-client/query';
import { AgentMark, Button, Icon, Markdown, Pill, Spinner } from '@wrapt/ui';
import { useMutation, useQueryClient } from '@tanstack/react-query';
import { AlertTriangle, ChevronRight } from 'lucide-react';
import {
  EntityChip,
  guardedMutationFn,
  PersonAvatar,
  PersonName,
  useWriteState,
} from '@/shell/sdk';
import { threadQuery } from '../api';
import { MessageAttachments } from '../attachments/MessageAttachments';
import { agentName } from '../format';
import { reportFailure } from '../hooks/use-thread-actions';
import { resendMessage } from '../requests';
import type { Thread, ThreadAgent } from '../types';
import { Gutter, MsgShell, Who } from './parts';
import type { AgentRow, ReasoningRow, UserRow } from './timeline';
import { useBlob } from './use-blob';

const renderRef = (ref: string, label: string | undefined) => (
  <EntityChip refId={ref} title={label} />
);

/** Agent and user text: Markdown, with `[[T-205]]` as an entity chip. */
export function RichText({ text }: { text: string }) {
  return (
    <div className="leading-relaxed [&_ol]:my-0.5 [&_ol]:pl-5 [&_p]:mb-1.5 [&_p:last-child]:mb-0 [&_ul]:my-0.5 [&_ul]:pl-5">
      <Markdown markdown={text} renderRef={renderRef} />
    </div>
  );
}

const ConsoleTag = () => <Pill variant="neutral">in console</Pill>;

/** The text of a message stored as a blob: quiet while it loads, one line when it fails. */
function BlobText({ threadKey, textRef }: { threadKey: string; textRef: string }) {
  const blob = useBlob(threadKey, textRef, true);
  if (blob.isError) return <p className="text-sm text-fg-3">Could not load the message.</p>;
  if (blob.data === undefined) return <p className="text-sm text-fg-3">Loading the message…</p>;
  return <RichText text={blob.data} />;
}

/**
 * A person's avatar beside a message: a rounded square of the agent mark's size and placement
 * (`AgentMessage`), so both rows' text starts in the same column.
 */
const PERSON_MARK = 'mt-0.5 size-4.5 text-[8px]';

/**
 * Under a message that may not have reached the agent, because its container stopped: it says so
 * and offers to send it again. Wrapt does not repeat it by itself: the agent may have started on
 * it already.
 */
function Undelivered({
  row,
  thread,
  canTalk,
}: {
  row: UserRow;
  thread: Pick<Thread, 'key' | 'status'>;
  canTalk: boolean;
}) {
  const queryClient = useQueryClient();
  const writeState = useWriteState();
  const again = useMutation({
    mutationFn: guardedMutationFn(() => resendMessage(thread.key, row.seq, newIdempotencyKey())),
    onSuccess: () => {
      void queryClient.invalidateQueries({ queryKey: threadQuery(thread.key).queryKey });
    },
    onError: (error) => {
      reportFailure('Could not send the message again', error);
    },
  });
  // The server resumes a suspended thread; an ended or queued one takes no message.
  const takes = !['queued', 'done', 'failed'].includes(thread.status);
  return (
    <div
      role="group"
      aria-label="May not have arrived"
      className="mt-1.5 flex flex-wrap items-center gap-2 text-xs text-fg-2"
    >
      <Icon icon={AlertTriangle} size={13} className="flex-none text-warn-ink" />
      <span>This message may not have reached the agent.</span>
      {row.undelivered === 'resent' || again.isSuccess ? (
        <span className="text-fg-3">Sent again.</span>
      ) : canTalk && takes ? (
        <Button
          size="sm"
          disabled={again.isPending || writeState.disabled}
          onClick={() => {
            again.mutate();
          }}
        >
          Send again
        </Button>
      ) : null}
    </div>
  );
}

export function UserMessage({
  row,
  thread,
  canTalk,
}: {
  row: UserRow;
  thread: Pick<Thread, 'key' | 'status'>;
  canTalk: boolean;
}) {
  return (
    <MsgShell lead={<PersonAvatar userId={row.by} shape="square" className={PERSON_MARK} />}>
      <Who
        name={row.by ? <PersonName userId={row.by} /> : 'Someone'}
        at={row.at}
        extra={
          <>
            {row.inConsole ? <ConsoleTag /> : null}
            {row.queued ? <Pill variant="idle">Queued</Pill> : null}
            {row.waitingForConsole ? (
              <Pill variant="idle">Console has the agent; sent when it is idle</Pill>
            ) : null}
          </>
        }
      />
      <div
        className={`rounded-lg border border-line bg-sunken px-3 py-2${
          row.queued || row.waitingForConsole ? ' opacity-75' : ''
        }`}
      >
        {row.textRef !== undefined ? (
          <BlobText threadKey={thread.key} textRef={row.textRef} />
        ) : (
          <RichText text={row.text} />
        )}
        <MessageAttachments attachments={row.attachments} />
      </div>
      {row.undelivered ? <Undelivered row={row} thread={thread} canTalk={canTalk} /> : null}
    </MsgShell>
  );
}

export function AgentMessage({ row, agent }: { row: AgentRow; agent: ThreadAgent }) {
  const name = agentName(agent);
  return (
    <MsgShell lead={<AgentMark agent={agent} label={name} size="sm" className="mt-0.5" />}>
      <Who
        name={name}
        at={row.at}
        extra={
          <>
            {row.inConsole ? <ConsoleTag /> : null}
            {row.partial ? <Spinner label="Writing" /> : null}
          </>
        }
      />
      <div data-partial={row.partial ? 'true' : undefined}>
        <RichText text={row.text} />
      </div>
    </MsgShell>
  );
}

/** The agent's reasoning summary: collapsed (`details`), quiet. */
export function Reasoning({ row }: { row: ReasoningRow }) {
  return (
    <MsgShell lead={<Gutter />}>
      <details className="group text-sm text-fg-3">
        <summary className="flex cursor-pointer list-none items-center gap-1 [&::-webkit-details-marker]:hidden">
          <ChevronRight
            aria-hidden="true"
            className="size-3.5 transition-transform group-open:rotate-90"
          />
          Reasoning
        </summary>
        <p className="mt-1 pl-4.5 whitespace-pre-wrap">{row.summary}</p>
      </details>
    </MsgShell>
  );
}
