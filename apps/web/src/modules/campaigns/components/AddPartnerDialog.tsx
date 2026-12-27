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
  SegmentedControl,
} from '@wrapt/ui';
import { newIdempotencyKey } from '@wrapt/api-client/query';
import { useMutation } from '@tanstack/react-query';
import { useId, useRef, useState } from 'react';
import { createPartner } from '../api';
import { PARTNER_STAGE_LABEL, type Campaign, type NewPartner, type PartnerStage } from '../types';
import { SELECT_CLASS } from './ListControls';
import { Field } from './NewCampaignDialog';
import { PersonCombobox } from './PersonCombobox';
import { reportFailure } from './partner-failure';

type Who = 'existing' | 'new';

/** A partner can start in the stages before any access; access itself is recorded afterwards. */
const START_STAGES = [
  'researching',
  'contacted',
  'replied',
  'declined',
] as const satisfies readonly PartnerStage[];

/**
 * Add a partner: an existing CRM person picked by name, or a new person by name and optional email, plus
 * the outlet, its address and the starting stage. Mount it per use.
 */
export function AddPartnerDialog({
  campaign,
  open,
  onOpenChange,
  onAdded,
}: {
  campaign: Campaign;
  open: boolean;
  onOpenChange: (open: boolean) => void;
  onAdded: (id: string) => void;
}) {
  const id = useId();
  const [who, setWho] = useState<Who>('existing');
  const [personKey, setPersonKey] = useState('');
  const [name, setName] = useState('');
  const [email, setEmail] = useState('');
  const [outlet, setOutlet] = useState('');
  const [url, setUrl] = useState('');
  const [stage, setStage] = useState<PartnerStage>('researching');
  const [problem, setProblem] = useState<string>();

  // One key per attempt series: a retry of the same content reuses it, so a lost response cannot
  // add the partner twice; changed content is a different request and gets a fresh key.
  const attempt = useRef<{ content: string; key: string }>({ content: '', key: '' });
  const keyFor = (body: NewPartner): string => {
    const content = JSON.stringify(body);
    if (attempt.current.key === '' || attempt.current.content !== content) {
      attempt.current = { content, key: newIdempotencyKey() };
    }
    return attempt.current.key;
  };

  const save = useMutation({
    mutationFn: (body: NewPartner) => createPartner(campaign.key, body, keyFor(body)),
    onSuccess: (partner) => {
      onAdded(partner.id);
      onOpenChange(false);
    },
    onError: (error) => {
      reportFailure(error, setProblem);
    },
  });

  const submit = (): void => {
    setProblem(undefined);
    if (who === 'existing' && personKey.trim() === '') {
      setProblem('Choose the CRM person, or switch to “New person”.');
      return;
    }
    if (who === 'new' && name.trim() === '') {
      setProblem('Enter the partner’s full name.');
      return;
    }
    if (outlet.trim() === '') {
      setProblem('Enter the outlet, such as a blog or channel name.');
      return;
    }
    const person: Pick<NewPartner, 'person_key' | 'new_person'> =
      who === 'existing'
        ? { person_key: personKey.trim() }
        : {
            new_person: {
              full_name: name.trim(),
              ...(email.trim() === '' ? {} : { email: email.trim() }),
            },
          };
    save.mutate({
      ...person,
      outlet: outlet.trim(),
      ...(url.trim() === '' ? {} : { outlet_url: url.trim() }),
      stage,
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
            <DialogTitle className="text-[16px]">Add partner</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              {campaign.key} · {campaign.name}
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <SegmentedControl<Who>
              label="Who is the partner"
              value={who}
              options={[
                { value: 'existing', label: 'Existing person' },
                { value: 'new', label: 'New person' },
              ]}
              onValueChange={(next) => {
                setWho(next);
                setPersonKey('');
                setProblem(undefined);
              }}
            />
            {who === 'existing' ? (
              <Field label="CRM person" id={`${id}-person`} hint="Search the CRM by name.">
                <PersonCombobox
                  id={`${id}-person`}
                  label="CRM person"
                  onPick={(person) => {
                    setPersonKey(person?.key ?? '');
                  }}
                />
              </Field>
            ) : (
              <div className="grid grid-cols-2 gap-3">
                <Field label="Full name" id={`${id}-name`}>
                  <Input
                    id={`${id}-name`}
                    value={name}
                    placeholder="Aisha Khan"
                    onChange={(event) => {
                      setName(event.target.value);
                    }}
                  />
                </Field>
                <Field label="Email (optional)" id={`${id}-email`}>
                  <Input
                    id={`${id}-email`}
                    type="email"
                    value={email}
                    placeholder="aisha@commitnotes.example"
                    onChange={(event) => {
                      setEmail(event.target.value);
                    }}
                  />
                </Field>
              </div>
            )}
            <Field label="Outlet" id={`${id}-outlet`}>
              <Input
                id={`${id}-outlet`}
                value={outlet}
                placeholder="Commit Notes"
                onChange={(event) => {
                  setOutlet(event.target.value);
                }}
              />
            </Field>
            <Field label="Outlet address" id={`${id}-url`}>
              <Input
                id={`${id}-url`}
                type="url"
                value={url}
                placeholder="https://commitnotes.example"
                onChange={(event) => {
                  setUrl(event.target.value);
                }}
              />
            </Field>
            <Field label="Stage" id={`${id}-stage`}>
              <select
                id={`${id}-stage`}
                className={SELECT_CLASS}
                value={stage}
                onChange={(event) => {
                  setStage(event.target.value as PartnerStage);
                }}
              >
                {START_STAGES.map((s) => (
                  <option key={s} value={s}>
                    {PARTNER_STAGE_LABEL[s]}
                  </option>
                ))}
              </select>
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
              Add partner
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
