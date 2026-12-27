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
import { patchPartner } from '../api';
import {
  DELIVERABLE_KINDS,
  DELIVERABLE_STATUSES,
  type Campaign,
  type DeliverableInput,
  type DeliverableKind,
  type DeliverableStatus,
  type Partner,
  type PartnerPatch,
} from '../types';
import { SELECT_CLASS } from './ListControls';
import { Field } from './NewCampaignDialog';
import { reportFailure, todayIso } from './partner-failure';

const KIND_LABEL: Readonly<Record<DeliverableKind, string>> = {
  review: 'Review',
  post: 'Post',
  video: 'Video',
  other: 'Other',
};
const STATUS_LABEL: Readonly<Record<DeliverableStatus, string>> = {
  planned: 'Planned',
  published: 'Published',
  dropped: 'Dropped',
};
const MAX_DELIVERABLES = 20;

interface Row {
  /** The id of an existing deliverable; empty for a new row. */
  id: string;
  kind: DeliverableKind;
  title: string;
  status: DeliverableStatus;
  url: string;
  due: string;
  publishedOn: string;
}

const rowOf = (d: Partner['deliverables'][number]): Row => ({
  id: d.id,
  kind: d.kind,
  title: d.title,
  status: d.status,
  url: d.url ?? '',
  due: d.due ?? '',
  publishedOn: d.published_on ?? '',
});

const emptyRow = (): Row => ({
  id: '',
  kind: 'review',
  title: '',
  status: 'planned',
  url: '',
  due: '',
  publishedOn: '',
});

/** The row as the server's input: empty text is left out. */
const inputOf = (r: Row): DeliverableInput => ({
  ...(r.id === '' ? {} : { id: r.id }),
  kind: r.kind,
  title: r.title.trim(),
  status: r.status,
  ...(r.url.trim() === '' ? {} : { url: r.url.trim() }),
  ...(r.due === '' ? {} : { due: r.due }),
  ...(r.publishedOn === '' ? {} : { published_on: r.publishedOn }),
});

/**
 * Edits what the partner owes us (the whole deliverables list) and their reach with its source.
 * Mount it per use: it starts from `partner`.
 */
export function EditPartnerDialog({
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
  const [rows, setRows] = useState<Row[]>(partner.deliverables.map(rowOf));
  const [audience, setAudience] = useState(
    partner.reach === null ? '' : String(partner.reach.audience),
  );
  const [source, setSource] = useState(partner.reach?.source ?? '');
  const [problem, setProblem] = useState<string>();

  const save = useMutation({
    mutationFn: (body: PartnerPatch) =>
      patchPartner(campaign.key, partner.id, body, partner.version),
    onSuccess: () => {
      onOpenChange(false);
    },
    onError: (error) => {
      reportFailure(error, setProblem);
    },
  });

  const change = (index: number, patch: Partial<Row>): void => {
    setRows((current) => current.map((r, i) => (i === index ? { ...r, ...patch } : r)));
  };

  const submit = (): void => {
    setProblem(undefined);
    if (rows.some((r) => r.title.trim() === '')) {
      setProblem('Give every deliverable a title.');
      return;
    }
    const patch: PartnerPatch = { deliverables: rows.map(inputOf) };
    if (audience.trim() !== '') {
      const people = Number(audience);
      if (!Number.isInteger(people) || people < 0) {
        setProblem('Reach is a whole number of people.');
        return;
      }
      if (source.trim() === '') {
        setProblem('Say where the reach number comes from.');
        return;
      }
      const same = partner.reach?.audience === people && partner.reach.source === source.trim();
      if (!same) patch.reach = { audience: people, source: source.trim(), as_of: todayIso() };
    }
    save.mutate(patch);
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[640px]">
        <form
          onSubmit={(event) => {
            event.preventDefault();
            submit();
          }}
        >
          <DialogHeader>
            <DialogTitle className="text-[16px]">Edit deliverables and reach</DialogTitle>
            <DialogDescription className="text-sm text-fg-3">
              {partner.person.name} · {partner.outlet}
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <fieldset className="flex flex-col gap-2">
              <legend className="mb-1 text-sm font-medium text-fg-2">Deliverables</legend>
              {rows.length === 0 ? <p className="text-sm text-fg-3">None promised yet.</p> : null}
              {rows.map((r, i) => {
                const published = r.status === 'published';
                return (
                  <div
                    key={r.id === '' ? `new-${String(i)}` : r.id}
                    role="group"
                    aria-label={`Deliverable ${String(i + 1)}`}
                    className="grid grid-cols-[110px_1fr_120px_auto] items-center gap-2"
                  >
                    <select
                      aria-label={`Deliverable ${String(i + 1)} kind`}
                      className={SELECT_CLASS}
                      value={r.kind}
                      onChange={(event) => {
                        change(i, { kind: event.target.value as DeliverableKind });
                      }}
                    >
                      {DELIVERABLE_KINDS.map((k) => (
                        <option key={k} value={k}>
                          {KIND_LABEL[k]}
                        </option>
                      ))}
                    </select>
                    <Input
                      aria-label={`Deliverable ${String(i + 1)} title`}
                      value={r.title}
                      placeholder="Honest review"
                      onChange={(event) => {
                        change(i, { title: event.target.value });
                      }}
                    />
                    <select
                      aria-label={`Deliverable ${String(i + 1)} status`}
                      className={SELECT_CLASS}
                      value={r.status}
                      onChange={(event) => {
                        change(i, { status: event.target.value as DeliverableStatus });
                      }}
                    >
                      {DELIVERABLE_STATUSES.map((s) => (
                        <option key={s} value={s}>
                          {STATUS_LABEL[s]}
                        </option>
                      ))}
                    </select>
                    <Button
                      type="button"
                      size="sm"
                      variant="ghost"
                      aria-label={`Remove deliverable ${String(i + 1)}`}
                      onClick={() => {
                        setRows((current) => current.filter((_, at) => at !== i));
                      }}
                    >
                      Remove
                    </Button>
                    <Input
                      aria-label={`Deliverable ${String(i + 1)} address`}
                      className="col-span-2"
                      type="url"
                      value={r.url}
                      placeholder="Where it was published"
                      onChange={(event) => {
                        change(i, { url: event.target.value });
                      }}
                    />
                    <Input
                      aria-label={`Deliverable ${String(i + 1)} ${published ? 'published on' : 'due'}`}
                      type="date"
                      value={published ? r.publishedOn : r.due}
                      onChange={(event) => {
                        change(
                          i,
                          published
                            ? { publishedOn: event.target.value }
                            : { due: event.target.value },
                        );
                      }}
                    />
                  </div>
                );
              })}
              <div>
                <Button
                  type="button"
                  size="sm"
                  disabled={rows.length >= MAX_DELIVERABLES}
                  onClick={() => {
                    setRows((current) => [...current, emptyRow()]);
                  }}
                >
                  Add deliverable
                </Button>
              </div>
            </fieldset>
            <div className="grid grid-cols-[160px_1fr] gap-3">
              <Field label="Reach (people)" id={`${id}-reach`}>
                <Input
                  id={`${id}-reach`}
                  type="number"
                  min={0}
                  value={audience}
                  placeholder="12400"
                  onChange={(event) => {
                    setAudience(event.target.value);
                  }}
                />
              </Field>
              <Field label="Where the number comes from" id={`${id}-source`}>
                <Input
                  id={`${id}-source`}
                  value={source}
                  placeholder="Newsletter dashboard, October"
                  onChange={(event) => {
                    setSource(event.target.value);
                  }}
                />
              </Field>
            </div>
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
              Save
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  );
}
