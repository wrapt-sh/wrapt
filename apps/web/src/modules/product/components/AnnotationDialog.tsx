import { toApiError } from '@wrapt/api-client/query';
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
import { createAnnotation } from '../api';
import { KINDS, type AnnotationKind } from '../changes';
import { problemOf } from '../errors';
import type { NewAnnotation } from '../types';
import { Choice, Field } from './insight-parts';

const MAX_LABEL = 200;
const MAX_REF = 300;

type Errors = Partial<Record<'kind' | 'at' | 'ends_at' | 'namespace' | 'ref' | 'label', string>>;

/** A UTC date and time of day as the ISO instant the API takes; `undefined` for an invalid pair. */
function instant(date: string, time: string): string | undefined {
  const ms = Date.parse(`${date}T${time === '' ? '00:00' : time}:00.000Z`);
  return Number.isNaN(ms) ? undefined : new Date(ms).toISOString();
}

function Form({ namespace, onClose }: { namespace: string | undefined; onClose: () => void }) {
  const id = useId();
  const now = new Date();
  const [kind, setKind] = useState<AnnotationKind>('release');
  const [date, setDate] = useState(now.toISOString().slice(0, 10));
  const [time, setTime] = useState(now.toISOString().slice(11, 16));
  const [endDate, setEndDate] = useState('');
  const [endTime, setEndTime] = useState('');
  const [ns, setNs] = useState(namespace ?? '');
  const [ref, setRef] = useState('');
  const [label, setLabel] = useState('');
  const [errors, setErrors] = useState<Errors>({});
  const [other, setOther] = useState<string[]>([]);

  const create = useMutation({
    mutationFn: createAnnotation,
    onSuccess: onClose,
    onError: (error) => {
      const api = toApiError(error);
      if (api.kind === 'validation') {
        const problem = problemOf(error);
        const found: Errors = {};
        for (const key of ['kind', 'at', 'ends_at', 'namespace', 'ref', 'label'] as const) {
          const text = problem.fields.get(`/${key}`);
          if (text) found[key] = text;
        }
        setErrors(found);
        setOther(
          problem.other.length > 0
            ? problem.other
            : problem.fields.size > Object.keys(found).length
              ? ['Some fields need another look.']
              : [],
        );
      } else {
        setOther([
          api.kind === 'forbidden'
            ? 'You cannot add annotations.'
            : api.kind === 'offline' || api.kind === 'maintenance'
              ? api.message
              : 'The annotation was not saved. Try again.',
        ]);
      }
    },
  });

  const submit = (): void => {
    const found: Errors = {};
    const trimmed = label.trim();
    if (trimmed === '' || trimmed.length > MAX_LABEL) found.label = 'Use 1 to 200 characters.';
    if (ref.trim().length > MAX_REF) found.ref = 'Use at most 300 characters.';
    const at = date === '' ? undefined : instant(date, time);
    if (at === undefined) found.at = 'Choose a date.';
    let endsAt: string | undefined;
    if (endDate !== '' || endTime !== '') {
      endsAt = endDate === '' ? undefined : instant(endDate, endTime);
      if (endsAt === undefined) found.ends_at = 'Choose an end date.';
      else if (at !== undefined && Date.parse(endsAt) <= Date.parse(at))
        found.ends_at = 'The end must be after the start.';
    }
    setErrors(found);
    setOther([]);
    if (Object.keys(found).length > 0 || at === undefined) return;
    const body: NewAnnotation = {
      kind,
      at,
      label: trimmed,
      ...(endsAt ? { ends_at: endsAt } : {}),
      ...(ns.trim() === '' ? {} : { namespace: ns.trim() }),
      ...(ref.trim() === '' ? {} : { ref: ref.trim() }),
    };
    create.mutate(body);
  };

  const field = (key: keyof Errors, suffix: string) => ({
    id: `${id}-${suffix}`,
    'aria-invalid': errors[key] ? (true as const) : undefined,
    'aria-describedby': errors[key] ? `${id}-${suffix}-error` : undefined,
  });

  return (
    <form
      noValidate
      onSubmit={(e) => {
        e.preventDefault();
        submit();
      }}
    >
      <DialogHeader>
        <DialogTitle className="text-[16px]">New annotation</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          Mark a change that can move a metric. It shows on the charts and in What moved.
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        {other.map((text) => (
          <p key={text} role="alert" className="text-sm text-bad-ink">
            {text}
          </p>
        ))}
        <Field label="Kind" id={`${id}-kind`} error={errors.kind}>
          <Choice label="Kind" value={kind} options={KINDS} onChange={setKind} />
        </Field>
        <div className="grid grid-cols-2 gap-3">
          <Field label="Date (UTC)" id={`${id}-date`} error={errors.at}>
            <Input
              {...field('at', 'date')}
              type="date"
              value={date}
              onChange={(e) => {
                setDate(e.target.value);
              }}
            />
          </Field>
          <Field label="Time (UTC)" id={`${id}-time`}>
            <Input
              id={`${id}-time`}
              type="time"
              value={time}
              onChange={(e) => {
                setTime(e.target.value);
              }}
            />
          </Field>
          <Field label="End date (UTC)" id={`${id}-end-date`} error={errors.ends_at}>
            <Input
              {...field('ends_at', 'end-date')}
              type="date"
              value={endDate}
              onChange={(e) => {
                setEndDate(e.target.value);
              }}
            />
          </Field>
          <Field label="End time (UTC)" id={`${id}-end-time`} hint="Optional.">
            <Input
              id={`${id}-end-time`}
              type="time"
              value={endTime}
              onChange={(e) => {
                setEndTime(e.target.value);
              }}
            />
          </Field>
        </div>
        <Field
          label="Namespace"
          id={`${id}-namespace`}
          hint="Leave empty for every namespace."
          error={errors.namespace}
        >
          <Input
            {...field('namespace', 'namespace')}
            value={ns}
            onChange={(e) => {
              setNs(e.target.value);
            }}
          />
        </Field>
        <Field
          label="Ref"
          id={`${id}-ref`}
          hint="Optional: a task or test key, a pull request link or a version."
          error={errors.ref}
        >
          <Input
            {...field('ref', 'ref')}
            value={ref}
            onChange={(e) => {
              setRef(e.target.value);
            }}
          />
        </Field>
        <Field label="Label" id={`${id}-label`} error={errors.label}>
          <Input
            {...field('label', 'label')}
            value={label}
            onChange={(e) => {
              setLabel(e.target.value);
            }}
          />
        </Field>
      </DialogBody>
      <DialogFooter>
        <Button type="button" onClick={onClose}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" disabled={create.isPending}>
          Create
        </Button>
      </DialogFooter>
    </form>
  );
}

/** "New annotation" (PA-FR-41): a manual change entered by hand, with an idempotency key. */
export function AnnotationDialog({
  namespace,
  onClose,
}: {
  namespace: string | undefined;
  onClose: () => void;
}) {
  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <Form namespace={namespace} onClose={onClose} />
      </DialogContent>
    </Dialog>
  );
}
