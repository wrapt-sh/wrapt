import { toApiError } from '@wrapt/api-client/query';
import { Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { isProposed, lifecycleAction } from '../api';
import type { Campaign, Proposed } from '../types';
import { actionErrorText } from './action-error';
import { LifecycleDialog } from './LifecycleDialog';
import { Field } from './NewCampaignDialog';

/** Admin only (plan R1): reopens a stopped campaign (a closed one is read-only); the reason is required and goes in the log. */
export function ReopenDialog({
  campaign,
  open,
  onOpenChange,
  onProposed,
}: {
  campaign: Campaign;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onProposed: (proposal: Proposed) => void;
}) {
  const id = useId();
  const [reason, setReason] = useState('');
  const [error, setError] = useState<string>();
  const close = (next: boolean): void => {
    if (!next) {
      setReason('');
      setError(undefined);
    }
    onOpenChange(next);
  };
  const reopen = useMutation({
    mutationFn: (text: string) =>
      lifecycleAction(campaign.key, 'reopen', { reason: text }, campaign.version),
    onSuccess: (result) => {
      if (isProposed(result)) onProposed(result);
      else notify({ title: `${campaign.key} reopened` });
      close(false);
    },
    onError: (e) => {
      if (toApiError(e).status === 403) notify({ title: actionErrorText(e) });
      setError(actionErrorText(e));
    },
  });
  return (
    <LifecycleDialog
      open={open}
      onOpenChange={close}
      title={`Reopen ${campaign.key}?`}
      subtitle={campaign.name}
      submitLabel="Reopen campaign"
      pending={reopen.isPending}
      error={error}
      onSubmit={() => {
        setError(undefined);
        if (reason.trim() === '') {
          setError('Give a reason to reopen the campaign.');
          return;
        }
        reopen.mutate(reason.trim());
      }}
    >
      <Field
        label="Reason (required)"
        id={`${id}-reason`}
        hint="Recorded in the campaign's activity."
      >
        <Textarea
          id={`${id}-reason`}
          rows={2}
          value={reason}
          onChange={(event) => {
            setReason(event.target.value);
          }}
        />
      </Field>
    </LifecycleDialog>
  );
}
