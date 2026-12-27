import { useOptionalRealtimeClient } from '@wrapt/api-client/realtime/react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { approvalsQuery, previewsQuery } from '../api';
import { canParticipate } from '../permissions';
import type { Thread } from '../types';
import { Composer } from './Composer';
import { Conversation } from './ConversationView';
import { buildTimeline } from './timeline';
import { useThreadDeltas, useThreadEvents } from './use-thread-events';

/** The AG4 event that announces a new dev-server port on the thread's machine. */
const PREVIEW_OPENED = 'console.preview.opened';

const Notice = ({ children }: { children: React.ReactNode }) => (
  <p role="status" className="px-4.5 py-6 text-md text-fg-2">
    {children}
  </p>
);

/**
 * The chat view of a thread (AG6b D5 to D7): history and live events, the partial agent text, the
 * approvals, and the composer under them. A lost ACL replaces the view with a notice.
 */
export function ChatBody({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const queryClient = useQueryClient();
  const { events, status, retry } = useThreadEvents(thread.key);
  const deltas = useThreadDeltas(thread.key);
  const approvals = useQuery(approvalsQuery(thread.key));
  const previews = useQuery(previewsQuery(thread.key));
  const [consoleQueued, setConsoleQueued] = useState<ReadonlySet<number>>(new Set());
  const onQueuedByConsole = useCallback((seq: number) => {
    setConsoleQueued((prev) => new Set(prev).add(seq));
  }, []);

  // An approval event means the server's list changed too.
  const approvalEvents = events.filter((e) => e.kind.startsWith('approval.')).length;
  useEffect(() => {
    if (approvalEvents > 0)
      void queryClient.invalidateQueries({ queryKey: approvalsQuery(thread.key).queryKey });
  }, [approvalEvents, thread.key, queryClient]);

  // Aux queries have no realtime topic: a change of the thread (its `entity:TH-n` refetch) means a
  // dev server may have come or gone.
  const seenVersion = useRef(thread.version);
  useEffect(() => {
    if (seenVersion.current === thread.version) return;
    seenVersion.current = thread.version;
    void queryClient.invalidateQueries({ queryKey: previewsQuery(thread.key).queryKey });
  }, [thread.version, thread.key, queryClient]);

  // `console.preview.opened` has the thread as its subject (ADR-0053) and adds a port without
  // changing the thread's version, so the version check above would miss it.
  const realtime = useOptionalRealtimeClient();
  useEffect(
    () =>
      realtime?.onFrame('change', (frame) => {
        if (frame.event_type === PREVIEW_OPENED && frame.ref.toUpperCase() === thread.key)
          void queryClient.invalidateQueries({ queryKey: previewsQuery(thread.key).queryKey });
      }),
    [realtime, thread.key, queryClient],
  );

  const previewRows = previews.data?.items;
  const subagents = thread.subagents;
  const subagentCount = thread.subagent_count;
  const timeline = useMemo(
    () =>
      buildTimeline(events, deltas, approvals.data ?? [], {
        consoleQueued,
        ...(subagents ? { subagents, subagentCount } : {}),
        previews: (previewRows ?? []).map((p) => ({
          port: p.port,
          ...(p.process ? { process: p.process } : {}),
          at: p.first_seen_at,
        })),
      }),
    [events, deltas, approvals.data, consoleQueued, previewRows, subagents, subagentCount],
  );

  if (status === 'forbidden') return <Notice>You no longer have access to this thread</Notice>;
  return (
    <>
      {status === 'loading' && events.length === 0 ? (
        <Notice>Loading the conversation…</Notice>
      ) : null}
      {status === 'error' && events.length === 0 ? (
        <Notice>
          Could not load the conversation.{' '}
          <button type="button" className="underline" onClick={retry}>
            Try again
          </button>
        </Notice>
      ) : null}
      <Conversation
        thread={thread}
        timeline={timeline}
        canAnswer={canParticipate(thread, viewer)}
        settled={status === 'ready'}
      />
      <Composer thread={thread} onQueuedByConsole={onQueuedByConsole} />
    </>
  );
}
