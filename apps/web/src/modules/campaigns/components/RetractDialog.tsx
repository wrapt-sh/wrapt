import { toApiError } from '@wrapt/api-client/query';
import { Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { retractLead } from '../api';
import type { Campaign, Lead, LeadBasisKind } from '../types';
import { actionErrorText } from './action-error';
import { BASIS_LABEL, personName } from './lead-parts';
import { LifecycleDialog } from './LifecycleDialog';
import { Field } from './NewCampaignDialog';

/**
 * Retract one basis of a lead (mockup `cp-retract`): the reason is required, so the button stays
 * disabled until one is typed. The body is `{ person_key, basis, reason }`; the link stays on the
 * record, struck through, with the reason. Mount it per use.
 */
export function RetractDialog({
  campaign,
  lead,
  basis,
  open,
  onOpenChange,
}: {
  campaign: Campaign;
  lead: Lead;
  basis: LeadBasisKind;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const id = useId();
  const [reason, setReason] = useState('');
  const [error, setError] = useState<string>();

  const retract = useMutation({
    mutationFn: (text: string) =>
      retractLead(campaign.key, { person_key: lead.person_key, basis, reason: text }),
    onSuccess: () => {
      onOpenChange(false);
    },
    onError: (e) => {
      if (toApiError(e).status === 403) notify({ title: actionErrorText(e) });
      setError(actionErrorText(e));
    },
  });

  return (
    <LifecycleDialog
      open={open}
      onOpenChange={onOpenChange}
      title={`Retract the ${BASIS_LABEL[basis].toLowerCase()} link?`}
      subtitle={personName(lead)}
      submitLabel="Retract"
      pending={retract.isPending || reason.trim() === ''}
      error={error}
      onSubmit={() => {
        setError(undefined);
        if (reason.trim() === '') return;
        retract.mutate(reason.trim());
      }}
    >
      <Field
        label="Reason (required)"
        id={`${id}-reason`}
        hint="The link stays on the record, struck through, with this reason."
      >
        <Textarea
          id={`${id}-reason`}
          rows={3}
          value={reason}
          placeholder="For example: internal test submission from a colleague"
          onChange={(event) => {
            setReason(event.target.value);
          }}
        />
      </Field>
    </LifecycleDialog>
  );
}
