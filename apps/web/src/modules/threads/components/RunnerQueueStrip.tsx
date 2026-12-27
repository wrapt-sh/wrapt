import { Button, Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { isRunnerQueueReason, queueReasonText } from '../format';
import { canContinueOnRunner } from '../permissions';
import type { Thread } from '../types';

const ContinueOnRunnerDialog = lazy(() => import('./ContinueOnRunnerDialog'));

/**
 * Why a thread waits for its runner (OV4e; mockup `runnerQueueRow`): a strip under the thread
 * header with the sentence and, for the owner, "Continue on another runner" at the right. Other
 * queue reasons stay in the composer. Nothing when the thread does not wait for a runner.
 */
export function RunnerQueueStrip({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const [continuing, setContinuing] = useState(false);
  const reason = thread.queue_reason;
  if (thread.status !== 'queued' || !reason || !isRunnerQueueReason(reason)) return null;
  return (
    <div
      role="status"
      className="flex items-center gap-1.75 border-b border-line bg-sunken px-3 py-1.5 text-sm text-warn-ink sm:px-4.5"
    >
      <Icon icon={Info} size={13} className="flex-none" />
      <span className="min-w-0 flex-1">
        {queueReasonText(reason, thread.agent, thread.queue_runner)}
      </span>
      {canContinueOnRunner(thread, viewer) ? (
        <Button
          size="sm"
          className="flex-none"
          onClick={() => {
            setContinuing(true);
          }}
        >
          Continue on another runner
        </Button>
      ) : null}
      {continuing ? (
        <Suspense fallback={null}>
          <ContinueOnRunnerDialog
            thread={thread}
            onClose={() => {
              setContinuing(false);
            }}
          />
        </Suspense>
      ) : null}
    </div>
  );
}
