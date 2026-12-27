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
import { useRouter } from '@tanstack/react-router';
import { useId, useState } from 'react';
import { createInsight, createMetric } from '../api';
import { problemOf, type WriteProblem } from '../errors';
import type { MetricSpec, SavedInsight } from '../types';
import { Choice, Field } from './insight-parts';

const MAX_NAME = 120;

function Problems({ problem }: { problem: WriteProblem | undefined }) {
  if (!problem) return null;
  return (
    <>
      {[...problem.fields.values(), ...problem.other].map((text) => (
        <p key={text} role="alert" className="text-sm text-bad-ink">
          {text}
        </p>
      ))}
    </>
  );
}

const Shell = ({
  title,
  description,
  onClose,
  children,
}: {
  title: string;
  description: string;
  onClose: () => void;
  children: React.ReactNode;
}) => (
  <Dialog
    open
    onOpenChange={(next) => {
      if (!next) onClose();
    }}
  >
    <DialogContent>
      <DialogHeader>
        <DialogTitle className="text-[16px]">{title}</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">{description}</DialogDescription>
      </DialogHeader>
      {children}
    </DialogContent>
  </Dialog>
);

/** "Save as insight": the Explore query as a named saved insight of the `product` module. */
export function SaveInsightDialog({
  kind,
  namespace,
  query,
  onSaved,
  onClose,
}: {
  kind: 'trend' | 'breakdown';
  namespace: string;
  query: Record<string, unknown>;
  onSaved: (saved: SavedInsight) => void;
  onClose: () => void;
}) {
  const id = useId();
  const [name, setName] = useState('');
  const [error, setError] = useState<string>();
  const [problem, setProblem] = useState<WriteProblem>();
  const save = useMutation({
    mutationFn: (trimmed: string) => createInsight({ kind, name: trimmed, namespace, query }),
    onSuccess: onSaved,
    onError: (e) => {
      setProblem(problemOf(e));
    },
  });
  return (
    <Shell
      title="Save as insight"
      description="The query is kept as a saved insight you can open again."
      onClose={onClose}
    >
      <form
        noValidate
        onSubmit={(e) => {
          e.preventDefault();
          const trimmed = name.trim();
          setProblem(undefined);
          if (trimmed === '') setError('Give the insight a name.');
          else if (trimmed.length > MAX_NAME) setError('Use at most 120 characters.');
          else {
            setError(undefined);
            save.mutate(trimmed);
          }
        }}
      >
        <DialogBody>
          <Problems problem={problem} />
          <Field label="Name" id={`${id}-name`} error={error}>
            <Input
              id={`${id}-name`}
              aria-invalid={error ? true : undefined}
              aria-describedby={error ? `${id}-name-error` : undefined}
              value={name}
              onChange={(e) => {
                setName(e.target.value);
              }}
            />
          </Field>
        </DialogBody>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={save.isPending}>
            Save
          </Button>
        </DialogFooter>
      </form>
    </Shell>
  );
}

const UNITS: { value: NonNullable<MetricSpec['unit']>; label: string }[] = [
  { value: 'account', label: 'Workspaces' },
  { value: 'user', label: 'Users' },
  { value: 'visitor', label: 'Visitors' },
];

/** "Save as metric draft": a catalog draft from the series, opened on its page once made. */
export function SaveMetricDialog({
  build,
  defaultUnit,
  onClose,
}: {
  build: (
    name: string,
    unit: NonNullable<MetricSpec['unit']>,
  ) => Parameters<typeof createMetric>[0] | undefined;
  defaultUnit: NonNullable<MetricSpec['unit']>;
  onClose: () => void;
}) {
  const id = useId();
  const router = useRouter();
  const [name, setName] = useState('');
  const [unit, setUnit] = useState(defaultUnit);
  const [error, setError] = useState<string>();
  const [problem, setProblem] = useState<WriteProblem>();
  const create = useMutation({
    mutationFn: createMetric,
    onSuccess: (made) => {
      onClose();
      void router.navigate({ to: '/product/metrics/$key', params: { key: made.key } });
    },
    onError: (e) => {
      setProblem(problemOf(e));
    },
  });
  return (
    <Shell
      title="Save as metric draft"
      description="The draft opens on its catalog page, where it can be certified."
      onClose={onClose}
    >
      <form
        noValidate
        onSubmit={(e) => {
          e.preventDefault();
          const trimmed = name.trim();
          setProblem(undefined);
          const body = trimmed === '' ? undefined : build(trimmed, unit);
          if (trimmed === '' || trimmed.length > 200) setError('Use 1 to 200 characters.');
          else if (!body) setError('This query cannot be a metric draft.');
          else {
            setError(undefined);
            create.mutate(body);
          }
        }}
      >
        <DialogBody>
          <Problems problem={problem} />
          <Field label="Name" id={`${id}-name`} error={error}>
            <Input
              id={`${id}-name`}
              aria-invalid={error ? true : undefined}
              aria-describedby={error ? `${id}-name-error` : undefined}
              value={name}
              onChange={(e) => {
                setName(e.target.value);
              }}
            />
          </Field>
          <Field label="Unit" id={`${id}-unit`}>
            <Choice label="Unit" value={unit} options={UNITS} onChange={setUnit} />
          </Field>
        </DialogBody>
        <DialogFooter>
          <Button type="button" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant="primary" disabled={create.isPending}>
            Create draft
          </Button>
        </DialogFooter>
      </form>
    </Shell>
  );
}
