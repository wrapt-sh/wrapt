import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useMutation } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { notify } from '@/shell/sdk';
import { createPartnerLink } from '../api';
import type { Campaign, Partner } from '../types';
import { Field } from './NewCampaignDialog';
import { reportFailure } from './partner-failure';

/** Creates the partner's tracked link from a destination address. Mount it per use. */
export function CreatePartnerLinkDialog({
  campaign,
  partner,
  open,
  onOpenChange,
}: {
  campaign: Campaign;
  partner: Partner;
  open: boolean;
  onOpenChange: (open: boolean) => void;
}) {
  const id = useId();
  const [destination, setDestination] = useState('');
  const [problem, setProblem] = useState<string>();
  const save = useMutation({
    mutationFn: (url: string) =>
      createPartnerLink(campaign.key, partner.id, { destination_url: url }),
    onSuccess: (result) => {
      if (result.warnings.length > 0) notify({ title: result.warnings.join(' ') });
      onOpenChange(false);
    },
    onError: (error) => {
      reportFailure(error, setProblem);
    },
  });
  const submit = (): void => {
    setProblem(undefined);
    if (destination.trim() === '') {
      setProblem('Enter the page the link should lead to.');
      return;
    }
    save.mutate(destination.trim());
  };
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[480px]">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">Create tracked link</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              {partner.person.name} · {partner.outlet}
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field label="Destination address" id={`${id}-url`}>
              <Input
                id={`${id}-url`}
                type="url"
                value={destination}
                placeholder="https://acme.example/pricing"
                onChange={(event) => {
                  setDestination(event.target.value);
                }}
              />
            </Field>
            {problem ? (
              <p role="alert" className="text-[12.5px] text-bad-ink">
                {problem}
              </p>
            ) : null}
          </DialogBody>
          <DialogFooter>
            <Button
              type="button"
              onClick={() => {
                onOpenChange(false);
              }}
            >
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={save.isPending}>
              Create link
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
