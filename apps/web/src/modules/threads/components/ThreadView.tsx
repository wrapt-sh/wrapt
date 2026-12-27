import { toApiError } from '@wrapt/api-client/query';
import { lazy, Suspense } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Button } from '@wrapt/ui';
import { usePhoneLayout } from '@/shell/sdk';
import { threadQuery } from '../api';
import { useThreadMode } from '../hooks/use-thread-mode';
import type { Thread } from '../types';
import { HandoverBanner } from './HandoverBanner';
import { RunnerQueueStrip } from './RunnerQueueStrip';
import { hasConsole, ThreadHeader, type ThreadMode } from './ThreadHeader';

/** The chat (Markdown, composer, streams) loads with the first thread, not with the route. */
const ChatBody = lazy(() => import('../chat/ChatBody').then((m) => ({ default: m.ChatBody })));

function Notice({ children }: { children: React.ReactNode }) {
  return <p className="px-4.5 py-6 text-md text-fg-2">{children}</p>;
}

const ConsoleView = lazy(() => import('../console/ConsoleView'));

/**
 * The conversation column of `/threads/$key` (AG6b C2): the header, the handover banner and the
 * conversation region. The chat body and the composer (Group D) fill the region in chat mode; the console is Group F.
 */
export function ThreadView({
  threadKey,
  mode: asked,
  onModeChange,
}: {
  threadKey: string;
  /** The view the address asks for (`?mode`), if any. */
  mode: ThreadMode | undefined;
  /** Writes the view to the address. */
  onModeChange: (mode: ThreadMode) => void;
}) {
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
  return <LoadedThread thread={query.data} asked={asked} show={onModeChange} />;
}

function LoadedThread({
  thread,
  asked,
  show,
}: {
  thread: Thread;
  asked: ThreadMode | undefined;
  show: (mode: ThreadMode) => void;
}) {
  const phone = usePhoneLayout();
  const view = useThreadMode(thread, asked, show);
  const onModeChange = view.change;
  // A runner without a console has no Console tab; a link that asks for it shows the chat.
  const mode = view.mode === 'console' && !hasConsole(thread) ? 'chat' : view.mode;
  return (
    <>
      {view.watch}
      <ThreadHeader thread={thread} mode={mode} onModeChange={onModeChange} />
      <RunnerQueueStrip thread={thread} />
      <HandoverBanner thread={thread} />
      <section aria-label="Conversation" data-mode={mode} className="flex min-h-0 flex-1 flex-col">
        {mode === 'console' && phone ? (
          <div
            data-slot="console-note"
            className="m-4 flex items-center gap-2.5 rounded-md bg-sunken p-3 text-md text-fg-2"
          >
            <span className="flex-1">Console is on desktop; use chat.</span>
            <Button
              size="sm"
              onClick={() => {
                onModeChange('chat');
              }}
            >
              Use chat
            </Button>
          </div>
        ) : mode === 'chat' ? (
          <Suspense fallback={<Notice>Loading the conversation…</Notice>}>
            <ChatBody key={thread.key} thread={thread} />
          </Suspense>
        ) : (
          <Suspense fallback={<Notice>Loading the console…</Notice>}>
            <ConsoleView thread={thread} />
          </Suspense>
        )}
      </section>
    </>
  );
}
