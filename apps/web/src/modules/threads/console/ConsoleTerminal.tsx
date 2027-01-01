import { Console, viewerTitle } from '@wrapt/media/console';
import { AgentMark } from '@wrapt/ui';
import { PersonAvatar, useCurrentUser } from '@/shell/sdk';
import { agentName } from '../format';
import type { Thread } from '../types';
import { getTicket } from './ticket';

/**
 * Reports real use of the terminal (typing, wheel, pointer) so presence stays fresh. The agent's
 * tab has the agent's mark and name, and each viewer (a handle from the gateway) is the person's
 * avatar, with who they are and whether they can type in its tooltip (OS5c-3 D3).
 */
export default function ConsoleTerminal({
  threadKey,
  agent,
  onActivity,
}: {
  threadKey: string;
  agent: Thread['agent'];
  onActivity: () => void;
}) {
  const me = useCurrentUser();
  const name = agentName(agent);
  return (
    <div
      className="flex min-h-0 flex-1 flex-col"
      onKeyDownCapture={onActivity}
      onWheelCapture={onActivity}
      onPointerDownCapture={onActivity}
    >
      <Console
        threadKey={threadKey}
        getTicket={getTicket}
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
