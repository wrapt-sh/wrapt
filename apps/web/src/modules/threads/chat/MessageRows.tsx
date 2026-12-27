import { AgentMark, Markdown, Pill, Spinner } from '@wrapt/ui';
import { ChevronRight } from 'lucide-react';
import { EntityChip, PersonAvatar, PersonName } from '@/shell/sdk';
import { MessageAttachments } from '../attachments/MessageAttachments';
import { agentName } from '../format';
import type { ThreadAgent } from '../types';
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

export function UserMessage({ row, threadKey }: { row: UserRow; threadKey: string }) {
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
          <BlobText threadKey={threadKey} textRef={row.textRef} />
        ) : (
          <RichText text={row.text} />
        )}
        <MessageAttachments attachments={row.attachments} />
      </div>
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
