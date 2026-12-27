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
import { recordAccess } from '../api';
import {
  ACCESS_KINDS,
  type AccessInput,
  type AccessKind,
  type Campaign,
  type Partner,
} from '../types';
import { SELECT_CLASS } from './ListControls';
import { Field } from './NewCampaignDialog';
import { reportFailure, todayIso } from './partner-failure';

const KIND_LABEL: Readonly<Record<AccessKind, string>> = {
  trial: 'Trial',
  free_plan: 'Free plan',
  other: 'Other',
};

/**
 * Records a trial or plan that was given to the partner by hand (the mockup's "Grant trial
 * access": nothing is granted here, the dialog only records it). Mount it per use.
 */
export function RecordAccessDialog({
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
  const [kind, setKind] = useState<AccessKind>('trial');
  const [days, setDays] = useState('');
  const [workspace, setWorkspace] = useState('');
  const [note, setNote] = useState('');
  const [grantedOn, setGrantedOn] = useState(todayIso());
  const [expiresOn, setExpiresOn] = useState('');
  const [problem, setProblem] = useState<string>();

  const save = useMutation({
    mutationFn: (body: AccessInput) =>
      recordAccess(campaign.key, partner.id, body, partner.version),
    onSuccess: () => {
      onOpenChange(false);
    },
    onError: (error) => {
      reportFailure(error, setProblem);
    },
  });

  const submit = (): void => {
    setProblem(undefined);
    const length = days.trim() === '' ? undefined : Number(days);
    if (length !== undefined && (!Number.isInteger(length) || length < 1 || length > 3650)) {
      setProblem('Length is a whole number of days from 1 to 3650.');
      return;
    }
    if (grantedOn === '') {
      setProblem('Choose the day the access was given.');
      return;
    }
    if (expiresOn !== '' && expiresOn < grantedOn) {
      setProblem('The expiry cannot be before the day it was given.');
      return;
    }
    save.mutate({
      kind,
      granted_at: grantedOn,
      ...(length === undefined ? {} : { length_days: length }),
      ...(expiresOn === '' ? {} : { expires_at: expiresOn }),
      ...(workspace.trim() === '' ? {} : { workspace: workspace.trim() }),
      ...(note.trim() === '' ? {} : { note: note.trim() }),
    });
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[520px]">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">Record trial access</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              {partner.person.name} · {partner.outlet}. This records access you gave by hand;
              nothing is sent from here.
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <div className="grid grid-cols-2 gap-3">
              <Field label="Kind" id={`${id}-kind`}>
                <select
                  id={`${id}-kind`}
                  className={SELECT_CLASS}
                  value={kind}
                  onChange={(event) => {
                    setKind(event.target.value as AccessKind);
                  }}
                >
                  {ACCESS_KINDS.map((k) => (
                    <option key={k} value={k}>
                      {KIND_LABEL[k]}
                    </option>
                  ))}
                </select>
              </Field>
              <Field label="Length (days)" id={`${id}-days`}>
                <Input
                  id={`${id}-days`}
                  type="number"
                  min={1}
                  max={3650}
                  value={days}
                  placeholder="60"
                  onChange={(event) => {
                    setDays(event.target.value);
                  }}
                />
              </Field>
              <Field label="Given on" id={`${id}-given`}>
                <Input
                  id={`${id}-given`}
                  type="date"
                  value={grantedOn}
                  onChange={(event) => {
                    setGrantedOn(event.target.value);
                  }}
                />
              </Field>
              <Field label="Expires on" id={`${id}-expires`} hint="Leave empty to use the length.">
                <Input
                  id={`${id}-expires`}
                  type="date"
                  value={expiresOn}
                  onChange={(event) => {
                    setExpiresOn(event.target.value);
                  }}
                />
              </Field>
            </div>
            <Field label="Workspace" id={`${id}-workspace`}>
              <Input
                id={`${id}-workspace`}
                value={workspace}
                placeholder="commitnotes-trial"
                onChange={(event) => {
                  setWorkspace(event.target.value);
                }}
              />
            </Field>
            <Field label="Note" id={`${id}-note`}>
              <Input
                id={`${id}-note`}
                value={note}
                onChange={(event) => {
                  setNote(event.target.value);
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
              Record access
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
