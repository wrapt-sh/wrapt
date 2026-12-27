import { toApiError } from '@wrapt/api-client/query';
import { Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { isProposed, lifecycleAction } from '../api';
import type { Campaign, PauseBody, Proposed } from '../types';
import { actionErrorText } from './action-error';
import { LifecycleDialog } from './LifecycleDialog';
import { Field } from './NewCampaignDialog';

/** Pause with an optional note; the page shows the note while the campaign is paused. */
export function PauseDialog({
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
  const [note, setNote] = useState('');
  const [error, setError] = useState<string>();
  const close = (next: boolean): void => {
    if (!next) {
      setNote('');
      setError(undefined);
    }
    onOpenChange(next);
  };
  const pause = useMutation({
    mutationFn: (body: PauseBody) => lifecycleAction(campaign.key, 'pause', body, campaign.version),
    onSuccess: (result) => {
      if (isProposed(result)) onProposed(result);
      else notify({ title: `${campaign.key} paused` });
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
      title={`Pause ${campaign.key}?`}
      subtitle={campaign.name}
      submitLabel="Pause campaign"
      pending={pause.isPending}
      error={error}
      onSubmit={() => {
        setError(undefined);
        pause.mutate(note.trim() === '' ? {} : { note: note.trim() });
      }}
    >
      <Field
        label="Note (optional)"
        id={`${id}-note`}
        hint="Shown on the page while the campaign is paused."
      >
        <Textarea
          id={`${id}-note`}
          rows={2}
          value={note}
          placeholder="For example: waiting for the new landing page"
          onChange={(event) => {
            setNote(event.target.value);
          }}
        />
      </Field>
    </LifecycleDialog>
  );
}
