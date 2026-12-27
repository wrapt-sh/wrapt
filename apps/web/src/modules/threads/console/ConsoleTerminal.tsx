import { Console, ConsoleTicketError, viewerTitle, type GetTicket } from '@wrapt/media/console';
import { AgentMark } from '@wrapt/ui';
import { moduleRequest, PersonAvatar, useCurrentUser } from '@/shell/sdk';
import { agentName } from '../format';
import type { Thread } from '../types';

/**
 * The browser console is AG4's `<Console>` (ADR-0053). It reuses the shell's API client for the
 * ticket, so the CSRF header, `Harness-Client` and the sign-in-again callback behave as for any
 * module call. The role decides read-only: the server answers a viewer with a read-only ticket and
 * the console shows its own "Read-only" mark. Module-level so the identity is stable across renders
 * (the console reconnects when `getTicket` changes).
 */
const getTicket: GetTicket = async (key) => {
  const result = await moduleRequest<Awaited<ReturnType<GetTicket>>>(
    'POST',
    '/api/v1/threads/{key}/console/ticket',
    { pathParams: { key }, body: { kind: 'console' } },
  );
  if (result.data === undefined || !result.response.ok)
    throw new ConsoleTicketError(result.response.status);
  return result.data;
};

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
