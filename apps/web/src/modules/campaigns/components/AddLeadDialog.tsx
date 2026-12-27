import { toApiError } from '@wrapt/api-client/query';
import { Input, Textarea } from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { addLead } from '../api';
import type { Campaign, NewLead } from '../types';
import { actionErrorText } from './action-error';
import { LifecycleDialog } from './LifecycleDialog';
import { Field } from './NewCampaignDialog';
import { PersonCombobox } from './PersonCombobox';

/**
 * Link a person to the campaign by hand (basis `manual`). At least one piece of evidence is
 * required: what was seen, a quote or a link. A person already linked by hand answers 409
 * `campaigns.lead_exists`, shown as text. Mount it per use.
 */
export function AddLeadDialog({
  campaign,
  open,
  onOpenChange,
}: {
  campaign: Campaign;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const id = useId();
  const [personKey, setPersonKey] = useState('');
  const [text, setText] = useState('');
  const [quote, setQuote] = useState('');
  const [url, setUrl] = useState('');
  const [problem, setProblem] = useState<string>();

  const evidence = {
    ...(text.trim() === '' ? {} : { text: text.trim() }),
    ...(quote.trim() === '' ? {} : { quote: quote.trim() }),
    ...(url.trim() === '' ? {} : { url: url.trim() }),
  };
  const hasEvidence = Object.keys(evidence).length > 0;

  const link = useMutation({
    mutationFn: (body: NewLead) => addLead(campaign.key, body),
    onSuccess: () => {
      onOpenChange(false);
    },
    onError: (e) => {
      if (toApiError(e).status === 403) notify({ title: actionErrorText(e) });
      // The words for `lead_exists` and `evidence_required` come from the module's table.
      setProblem(actionErrorText(e));
    },
  });

  return (
    <LifecycleDialog
      open={open}
      onOpenChange={onOpenChange}
      title="Link a person by hand"
      subtitle={`${campaign.key} · ${campaign.name}`}
      submitLabel="Link person"
      pending={link.isPending || personKey === '' || !hasEvidence}
      error={problem}
      onSubmit={() => {
        setProblem(undefined);
        if (personKey === '' || !hasEvidence) return;
        link.mutate({
          person_key: personKey,
          evidence,
        });
      }}
    >
      <Field label="CRM person" id={`${id}-person`} hint="Search the CRM by name.">
        <PersonCombobox
          id={`${id}-person`}
          label="CRM person"
          onPick={(person) => {
            setPersonKey(person?.key ?? '');
            setProblem(undefined);
          }}
        />
      </Field>
      <Field
        label="What you saw (evidence)"
        id={`${id}-text`}
        hint="Evidence is required: what you saw, a quote or a link."
      >
        <Textarea
          id={`${id}-text`}
          rows={2}
          value={text}
          placeholder="For example: asked about us at the Berlin meetup"
          onChange={(event) => {
            setText(event.target.value);
          }}
        />
      </Field>
      <Field label="Quote" id={`${id}-quote`}>
        <Input
          id={`${id}-quote`}
          value={quote}
          onChange={(event) => {
            setQuote(event.target.value);
          }}
        />
      </Field>
      <Field label="Link" id={`${id}-url`}>
        <Input
          id={`${id}-url`}
          type="url"
          value={url}
          placeholder="https://notes.acme.example/meetup"
          onChange={(event) => {
            setUrl(event.target.value);
          }}
        />
      </Field>
    </LifecycleDialog>
  );
}
