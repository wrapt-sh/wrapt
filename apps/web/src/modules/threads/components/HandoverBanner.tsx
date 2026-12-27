import { Button } from '@wrapt/ui';
import { useState } from 'react';
import { PersonName, useCurrentUser, usePerson } from '@/shell/sdk';
import { problemReason } from '../errors';
import { useThreadActions } from '../hooks/use-thread-actions';
import { canManage } from '../permissions';
import type { Thread } from '../types';

/**
 * The pending handover under the header (D10): the new owner is asked to accept or decline; the
 * owner (and administrators) see who it waits for and can withdraw it.
 */
export function HandoverBanner({ thread }: { thread: Thread }) {
  const viewer = useCurrentUser();
  const actions = useThreadActions(thread);
  const [refused, setRefused] = useState(false);
  const handover = thread.handover;
  const target = usePerson(handover?.to_user).person;
  if (handover?.phase !== 'requested') return null;
  const incoming = handover.to_user === viewer.id;
  if (!incoming && !canManage(thread, viewer)) return null;
  return (
    <div
      role="status"
      aria-label="Handover"
      className="flex flex-wrap items-center gap-2.5 border-b border-line bg-sunken px-4.5 py-2 text-md"
    >
      {incoming ? (
        <>
          <span>
            <PersonName userId={handover.from_user} className="font-medium" /> wants to hand this
            thread over to you
          </span>
          <span className="flex-1" />
          <Button
            size="sm"
            variant="primary"
            disabled={actions.writeState.disabled || actions.pending}
            onClick={() => {
              setRefused(false);
              actions.acceptHandover().catch((error: unknown) => {
                if (problemReason(error) === 'no_eligible_seat') setRefused(true);
              });
            }}
          >
            Accept
          </Button>
          <Button
            size="sm"
            disabled={actions.writeState.disabled || actions.pending}
            onClick={actions.declineHandover}
          >
            Decline
          </Button>
        </>
      ) : (
        <>
          <span>
            Waiting for <PersonName userId={handover.to_user} className="font-medium" /> to accept
          </span>
          <span className="flex-1" />
          <Button
            size="sm"
            disabled={actions.writeState.disabled || actions.pending}
            onClick={actions.declineHandover}
          >
            Withdraw
          </Button>
        </>
      )}
      {refused ? (
        <p role="alert" className="basis-full text-sm text-bad-ink">
          {target?.display_name ?? 'The new owner'} has no eligible account for this agent
        </p>
      ) : null}
    </div>
  );
}
