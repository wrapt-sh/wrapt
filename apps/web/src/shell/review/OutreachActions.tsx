import { Button, Icon } from '@wrapt/ui';
import { Info, Send } from 'lucide-react';
import { WriteGate } from '@/shell/states/WriteGate';
import { ReconnectEmailButton } from '../mail/ReconnectEmailButton';
import { useEmailState } from '../mail/useEmailState';

/** Email cannot be sent: the Google connection lacks `gmail.send`, or the server said so (409). */
function useEmailOff(forced: boolean): { off: boolean; reauth: boolean } {
  const email = useEmailState();
  return {
    off: forced || (!email.isLoading && email.state !== 'enabled'),
    reauth: email.state === 'reauth',
  };
}

/**
 * The decision buttons of an `outreach.send` card (mockup `mlReviewPage`): Send from my Gmail (the
 * approval) or, when email is not enabled, Reconnect Google; Edit; Reject.
 */
export function OutreachButtons({
  pending,
  forcedOff,
  canEdit,
  onSend,
  onEdit,
  onReject,
}: {
  pending: boolean;
  forcedOff: boolean;
  /** Only the person the draft is for may edit it; an alternate approver sends or rejects. */
  canEdit: boolean;
  onSend: () => void;
  onEdit: () => void;
  onReject: () => void;
}) {
  const email = useEmailState();
  const { off } = useEmailOff(forcedOff);
  return (
    <>
      <WriteGate>
        {(blocked) =>
          off ? (
            <ReconnectEmailButton disabled={blocked || pending} />
          ) : (
            <Button
              variant="primary"
              disabled={blocked || pending || email.isLoading}
              onClick={onSend}
            >
              <Icon icon={Send} />
              Send from my Gmail
            </Button>
          )
        }
      </WriteGate>
      {canEdit && (
        <WriteGate>
          {(blocked) => (
            <Button disabled={blocked || pending} onClick={onEdit}>
              Edit
            </Button>
          )}
        </WriteGate>
      )}
      <WriteGate>
        {(blocked) => (
          <Button variant="ghost" disabled={blocked || pending} onClick={onReject}>
            Reject
          </Button>
        )}
      </WriteGate>
    </>
  );
}

/** The warning above the buttons while email is not enabled; the draft stays open. */
export function OutreachNotEnabled({ forced }: { forced: boolean }) {
  const { off, reauth } = useEmailOff(forced);
  if (!off) return null;
  return (
    <div
      role="status"
      className="flex items-start gap-2 rounded-md bg-[color-mix(in_oklab,var(--warn)_14%,var(--surface))] px-3 py-2 text-[12.5px] text-warn-ink"
    >
      <Icon icon={Info} size={14} />
      <span>
        {reauth
          ? 'Google needs to be reconnected before you can send.'
          : 'Email is not enabled on your Google connection.'}{' '}
        Nothing is lost: the draft stays open here, and you can send it as soon as email is enabled.
      </span>
    </div>
  );
}
