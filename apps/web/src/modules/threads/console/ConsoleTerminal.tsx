import { Console, viewerTitle } from '@wrapt/media/console';
import { AgentMark } from '@wrapt/ui';
import { PersonAvatar, useCurrentUser } from '@/shell/sdk';
import { agentName, startingMinutes } from '../format';
import { lifecycleActions } from '../permissions';
import type { Thread } from '../types';
import { getTicket } from './ticket';

/** What the page knows about a thread whose terminal has no connection; true as long as it shows. */
function whyLost({ status, runner }: Thread): string | undefined {
  if (status === 'suspended') return 'The thread is not running (suspended).';
  if (runner && startingMinutes(runner) !== null)
    return 'No connection to the terminal while the runner is starting.';
  return undefined;
}

/**
 * Reports real use of the terminal (typing, wheel, pointer) so presence stays fresh. The agent's
 * tab has the agent's mark and name, and each viewer (a handle from the gateway) is the person's
 * avatar, with who they are and whether they can type in its tooltip (OS5c-3 D3).
 */
export default function ConsoleTerminal({
  thread,
  onActivity,
}: {
  thread: Thread;
  onActivity: () => void;
}) {
  const me = useCurrentUser();
  const { agent } = thread;
  const name = agentName(agent);
  const canResume = lifecycleActions(thread, me).includes('resume');
  return (
    <div
      className="flex min-h-0 flex-1 flex-col"
      onKeyDownCapture={onActivity}
      onWheelCapture={onActivity}
      onPointerDownCapture={onActivity}
    >
      <Console
        threadKey={thread.key}
        getTicket={getTicket}
        lostText={whyLost(thread)}
        hint={canResume ? 'Choose Resume in the thread’s menu to go on.' : undefined}
        retryOn={thread.status}
        agentLabel={name}
        agentIcon={<AgentMark agent={agent} label={name} size="sm" />}
        renderViewer={(viewer) => (
          <PersonAvatar
            handle={viewer.user}
            size="sm"
            describe={(person) => viewerTitle(viewer.user === me.handle ? 'You' : person, viewer)}
          />
        )}
      />
    </div>
  );
}
