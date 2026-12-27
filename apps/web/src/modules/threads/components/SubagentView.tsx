import { toApiError } from '@wrapt/api-client/query';
import { AgentMark, Button, Icon, Pill } from '@wrapt/ui';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Link } from '@tanstack/react-router';
import { ArrowLeft, Bot, Info } from 'lucide-react';
import { useEffect, useMemo } from 'react';
import { auxQueryOptions, useCurrentUser } from '@/shell/sdk';
import { approvalsQuery, threadQuery } from '../api';
import { ApprovalCard } from '../chat/ApprovalCard';
import { EMPTY_DELTAS } from '../chat/deltas';
import { AgentMessage, Reasoning, RichText } from '../chat/MessageRows';
import { SubagentCard } from '../chat/SubagentCard';
import { buildTimeline, subagentCall, type SubagentRow, type TimelineRow } from '../chat/timeline';
import { FileCard, ToolCard } from '../chat/ToolCards';
import { useSubagentEvents } from '../chat/use-subagent-events';
import { agentName, clockTime } from '../format';
import { canParticipate } from '../permissions';
import { fetchBlob } from '../requests';
import type { Thread } from '../types';
import { SubagentGlyph } from './SubagentGlyph';
import { SUBAGENT_PILL, subagentDuration, useSubagentNav } from './subagent-state';

const Notice = ({ children }: { children: React.ReactNode }) => (
  <p role="status" className="px-4.5 py-6 text-md text-fg-2">
    {children}
  </p>
);

/** The report is an `output` or, when large, a `blob:<id>` the existing blob route serves. */
function useReport(threadKey: string, row: SubagentRow | undefined) {
  const id = row?.outputRef?.replace(/^blob:/, '');
  return useQuery({
    ...auxQueryOptions<string>({
      module: 'threads',
      name: 'blob',
      params: `${threadKey}:${id ?? ''}`,
      fetch: async (signal) => ({
        data: await fetchBlob(threadKey, id ?? '', signal),
        response: new Response(),
      }),
    }),
    enabled: id !== undefined && row?.output === undefined,
  });
}

function InnerRow({
  row,
  thread,
  canAnswer,
}: {
  row: TimelineRow;
  thread: Thread;
  canAnswer: boolean;
}) {
  switch (row.kind) {
    case 'agent':
      return <AgentMessage row={row} agent={thread.agent} />;
    case 'reasoning':
      return <Reasoning row={row} />;
    case 'tool':
      return <ToolCard row={row} threadKey={thread.key} />;
    case 'file':
      return <FileCard row={row} threadKey={thread.key} />;
    case 'approval':
      return <ApprovalCard row={row} threadKey={thread.key} canAnswer={canAnswer} />;
    case 'subagent':
      return <SubagentCard row={row} threadKey={thread.key} canAnswer={canAnswer} />;
    default:
      return null;
  }
}

function StatePill({ status }: { status: SubagentRow['state'] }) {
  const label = SUBAGENT_PILL[status];
  if (status === 'failed')
    return (
      <Pill variant="neutral" className="text-bad-ink">
        <span aria-hidden="true" className="size-1.5 rounded-full bg-bad" />
        {label}
      </Pill>
    );
  const variant = status === 'running' ? 'run' : status === 'waiting' ? 'idle' : 'done';
  return <Pill variant={variant}>{label}</Pill>;
}

/**
 * One subagent of a thread (mockup `subPane`), read only: what the main agent asked, what the
 * subagent did, its approvals, and its report. It cannot be messaged; the footer says so.
 */
export function SubagentView({ threadKey, subagentId }: { threadKey: string; subagentId: string }) {
  const query = useQuery(threadQuery(threadKey));
  if (query.isPending) return <Notice>Loading thread…</Notice>;
  if (query.isError) {
    const status = toApiError(query.error).status;
    return (
      <Notice>
        {status === 403
          ? 'You no longer have access to this thread.'
          : status === 404
            ? 'This thread was not found.'
            : 'Could not load this thread.'}
      </Notice>
    );
  }
  return <Loaded thread={query.data} subagentId={subagentId} />;
}

function Loaded({ thread, subagentId }: { thread: Thread; subagentId: string }) {
  const viewer = useCurrentUser();
  const queryClient = useQueryClient();
  const { close } = useSubagentNav(thread.key);
  const { events, status, retry } = useSubagentEvents(thread.key, subagentId);
  const approvals = useQuery(approvalsQuery(thread.key));
  const approvalEvents = events.filter((e) => e.kind.startsWith('approval.')).length;
  useEffect(() => {
    if (approvalEvents > 0)
      void queryClient.invalidateQueries({ queryKey: approvalsQuery(thread.key).queryKey });
  }, [approvalEvents, thread.key, queryClient]);

  const listed = thread.subagents;
  const count = thread.subagent_count;
  const options = useMemo(
    () => (listed ? { subagents: listed, subagentCount: count } : {}),
    [listed, count],
  );
  // Twice over the same events: unscoped for the call itself (prompt, state, report), scoped for
  // what happened inside it.
  const call = useMemo(
    () => subagentCall(events, approvals.data ?? [], options, subagentId),
    [events, approvals.data, options, subagentId],
  );
  const inner = useMemo(
    () =>
      buildTimeline(events, EMPTY_DELTAS, approvals.data ?? [], { ...options, scope: subagentId })
        .rows,
    [events, approvals.data, options, subagentId],
  );
  const entry = listed?.find((s) => s.id === subagentId);
  const report = useReport(thread.key, call);
  const name = agentName(thread.agent);

  if (status === 'forbidden') return <Notice>You no longer have access to this thread</Notice>;
  if (!call && !entry) {
    if (status === 'loading') return <Notice>Loading the subagent…</Notice>;
    if (status === 'error')
      return (
        <Notice>
          Could not load the subagent.{' '}
          <button type="button" className="underline" onClick={retry}>
            Try again
          </button>
        </Notice>
      );
    return (
      <Notice>
        This subagent was not found.{' '}
        <Link to="/threads/$key" params={{ key: thread.key }} className="underline">
          Back to the thread
        </Link>
      </Notice>
    );
  }

  const state = call?.state ?? entry?.status ?? 'running';
  const title = call?.title ?? entry?.title ?? '';
  const kind = call?.subagentKind ?? entry?.kind ?? 'Agent';
  const startedAt = call?.startedAt ?? entry?.started_at;
  const duration =
    startedAt === undefined
      ? undefined
      : subagentDuration(startedAt, call?.finishedAt ?? entry?.finished_at);
  const reportText = call?.output ?? report.data;
  const canAnswer = canParticipate(thread, viewer);
  const hasReport = reportText !== undefined || call?.outputRef !== undefined;

  return (
    <>
      <header className="flex flex-wrap items-center gap-2.5 border-b border-line px-4.5 py-2.5">
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label="Back to the thread"
          title="Back to the thread"
          onClick={close}
        >
          <Icon icon={ArrowLeft} size={14} />
        </Button>
        <AgentMark agent={thread.agent} label={name} size="sm" />
        <button
          type="button"
          onClick={close}
          className="max-w-70 truncate text-[13px] text-fg-2 hover:text-fg hover:underline"
        >
          {thread.title}
        </button>
        <span className="text-fg-3">/</span>
        <Icon icon={Bot} size={14} className="text-fg-2" />
        <h2 className="min-w-0 truncate text-lg tracking-[-0.013em]">{title}</h2>
        <StatePill status={state} />
        <SubagentGlyph status={state} className="sr-only" />
      </header>
      <section
        aria-label="Subagent"
        className="flex min-h-0 flex-1 flex-col gap-3.5 overflow-y-auto px-5.5 py-4.5"
      >
        {call?.prompt ? (
          <div className="flex max-w-195 flex-col gap-1">
            <div className="inline-flex items-center gap-1.5 text-[11.5px] text-fg-3">
              <Icon icon={Bot} size={13} />
              {`${kind} subagent · started by ${name}${startedAt ? ` at ${clockTime(startedAt)}` : ''}`}
            </div>
            <div className="rounded-[10px] border border-dashed border-line-2 px-3 py-2 leading-relaxed text-fg-2">
              <RichText text={call.prompt} />
            </div>
          </div>
        ) : null}
        {inner.map((row) => (
          <div key={row.id}>
            <InnerRow row={row} thread={thread} canAnswer={canAnswer} />
          </div>
        ))}
        {hasReport ? (
          <div className="flex max-w-195 flex-col gap-1.5 pt-1">
            <div className="text-2xs font-medium tracking-eyebrow text-fg-3 uppercase">
              {`Report to ${name}${duration ? ` · ${duration}` : ''}`}
            </div>
            {reportText !== undefined ? (
              <RichText text={reportText} />
            ) : report.isError ? (
              <p className="text-fg-3">Could not load the report.</p>
            ) : (
              <p className="text-fg-3">Loading the report…</p>
            )}
          </div>
        ) : null}
      </section>
      <div className="border-t border-line px-5.5 py-3">
        <div className="flex max-w-195 items-center gap-2.5 rounded-[10px] border border-line bg-sunken px-3 py-2.5 text-[12.5px] text-fg-2">
          <Icon icon={Info} size={14} className="flex-none" />
          <span className="flex-1">
            {`Subagents work for ${name} and can’t be messaged. To steer this one, message the thread.`}
          </span>
          <Button size="sm" onClick={close}>
            Back to thread
          </Button>
        </div>
      </div>
    </>
  );
}
