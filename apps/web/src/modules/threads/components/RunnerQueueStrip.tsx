import { useQuery } from '@tanstack/react-query';
import { Button, Icon } from '@wrapt/ui';
import { Info } from 'lucide-react';
import { lazy, Suspense, useState } from 'react';
import { useCurrentUser } from '@/shell/sdk';
import { threadQuery } from '../api';
import { isRunnerQueueReason, queueReasonText, startingMinutes } from '../format';
import { canContinueOnRunner } from '../permissions';
import { RUNNER_POLL_MS } from '../slot-data';
import type { Thread } from '../types';

const ContinueOnRunnerDialog = lazy(() => import('./ContinueOnRunnerDialog'));

/** A thread in one of these has a machine that the runner serves. */
const SERVED: readonly Thread['status'][] = ['provisioning', 'resuming', 'running', 'idle'];

/** The runner that serves the thread's machine now. */
const servedBy = (thread: Thread): Thread['runner'] =>
  SERVED.includes(thread.status) ? thread.runner : null;

/** The thread waits for a runner, not for an account or a free place. */
const waitsForRunner = (thread: Thread): boolean =>
  thread.status === 'queued' &&
  Boolean(thread.queue_reason && isRunnerQueueReason(thread.queue_reason));

/** Why the thread waits for its runner, or that the runner of its machine starts again. */
function stripText(thread: Thread): string | null {
  if (waitsForRunner(thread) && thread.queue_reason)
    return queueReasonText(thread.queue_reason, thread.agent, thread.queue_runner);
  const runner = servedBy(thread);
  const minutes = runner ? startingMinutes(runner) : null;
  return runner && minutes !== null
    ? `${runner.name} is starting (about ${String(minutes)} min). Messages reach the agent when it is ready.`
    : null;
}

/**
 * Why a thread waits for its runner (OV4e; mockup `runnerQueueRow`): a strip under the thread
 * header with the sentence and, for the owner, "Continue on another runner" at the right. Other
 * queue reasons stay in the composer. The same strip says that the runner of a started thread starts
 * again. Nothing when the thread does not wait for a runner.
 */
export function RunnerQueueStrip({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const [continuing, setContinuing] = useState(false);
  const text = stripText(thread);
  useQuery({
    ...threadQuery(thread.key),
    enabled: waitsForRunner(thread) || Boolean(servedBy(thread)),
    refetchInterval: RUNNER_POLL_MS,
  });
  if (text === null) return null;
  return (
    <div
      role="status"
      className="flex items-center gap-1.75 border-b border-line bg-sunken px-3 py-1.5 text-sm text-warn-ink sm:px-4.5"
    >
      <Icon icon={Info} size={13} className="flex-none" />
      <span className="min-w-0 flex-1">{text}</span>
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
