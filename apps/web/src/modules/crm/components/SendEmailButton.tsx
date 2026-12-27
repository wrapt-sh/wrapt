import { Button, Icon } from '@wrapt/ui';
import { Send } from 'lucide-react';
import { useState } from 'react';
import { ComposeEmailDialog, hasDraft, useCurrentUser, usePluginEnabled } from '@/shell/sdk';
import { invalidateCrm } from '../api';
import type { ComposePrefill } from '../model/compose';

/**
 * The primary "Send email" button of a person or company (mockup `mlBtn`) and the compose dialog
 * it opens. Guests cannot send, so they get no button. The dialog opens again by itself on the
 * page the Google sign-in returns to, when a draft was kept for it (the dialog restores the text).
 */
export function SendEmailButton({
  prefill,
  onViewTimeline,
}: {
  prefill: ComposePrefill;
  onViewTimeline?: () => void;
}) {
  const user = useCurrentUser();
  const mailOn = usePluginEnabled('mail');
  // A draft kept before the Google redirect reopens the dialog on the page the person returns to.
  const [open, setOpen] = useState(() =>
    hasDraft(`${window.location.pathname}${window.location.search}`),
  );
  if (!mailOn || user.role === 'guest') return null;
  return (
    <>
      <Button
        size="sm"
        variant="primary"
        onClick={() => {
          setOpen(true);
        }}
      >
        <Icon icon={Send} size={14} />
        Send email
      </Button>
      <ComposeEmailDialog
        open={open}
        onOpenChange={setOpen}
        to={prefill.to}
        srcLabel={prefill.srcLabel}
        {...(prefill.ctx === undefined ? {} : { ctx: prefill.ctx })}
        {...(prefill.subject === undefined ? {} : { subject: prefill.subject })}
        sourceRef={prefill.sourceRef}
        subjectRefs={prefill.subjectRefs}
        onSent={() => {
          // The sent mail is on the timeline of the company and the person.
          void invalidateCrm();
        }}
        {...(onViewTimeline === undefined ? {} : { onViewTimeline })}
      />
    </>
  );
}
