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
  Textarea,
} from '@wrapt/ui';
import { useMutation, useQuery } from '@tanstack/react-query';
import { Link, useNavigate } from '@tanstack/react-router';
import { useState, type SubmitEvent } from 'react';
import { notify, usePluginEnabled, useShortcutScope } from '@/shell/sdk';
import { abTasksQuery, catalogMetricsQuery, propertiesQuery } from '../requests';
import type { CreateBody, PlanResult } from '../types';
import { createExperiment } from '../writes';
import { ErrorLine, Field, GRID2, SELECT_CLASS, errorText } from './form';
import { PowerCalculator } from './PowerCalculator';

export interface NewTestDialogProps {
  /** The task the test is proposed in, when the dialog opens from a task (`?task=T-12`). */
  originTask?: string | undefined;
  /** The name to start from (the task's title). */
  initialTitle?: string | undefined;
  onClose: () => void;
}

/** The value of the metric select that means "no catalog metric: I enter the results by hand". */
export const FREE_TEXT_METRIC = '__free';

const UNITS = [
  ['visitor', 'Visitor'],
  ['user', 'User'],
  ['account', 'Account'],
] as const;

/**
 * The "New A/B test" modal (mockup `modal exp`): the task it starts from (required, ABT-FR-01),
 * a name, the hypothesis, the primary metric from the catalog or free text, where it runs and the
 * unit, and the power calculator. *Create draft* makes a draft (`POST /ab`) and opens it on the
 * Drafts tab; the rest is filled in the draft's checklist.
 */
export function NewTestDialog({ originTask, initialTitle, onClose }: NewTestDialogProps) {
  useShortcutScope('overlay:ab-new');
  const navigate = useNavigate();
  // Tasks off (PL7): no task list is read; a task that came with `?task=` is still the origin.
  const tasksOn = usePluginEnabled('tasks');
  const tasks = useQuery({ ...abTasksQuery(), enabled: tasksOn });
  const metrics = useQuery(catalogMetricsQuery());
  const properties = useQuery(propertiesQuery());

  const [origin, setOrigin] = useState(originTask ?? '');
  const [title, setTitle] = useState(initialTitle ?? '');
  const [hypothesis, setHypothesis] = useState('');
  const [metric, setMetric] = useState('');
  const [freeMetric, setFreeMetric] = useState('');
  const [surface, setSurface] = useState<'web' | 'product'>('web');
  const [property, setProperty] = useState('');
  const [unit, setUnit] = useState('');
  const catalogPick = metrics.data?.items.find((m) => m.key === metric);
  const planMetric = catalogPick
    ? { key: catalogPick.key, version: catalogPick.current_version }
    : undefined;
  const [plan, setPlan] = useState<{ result: PlanResult; mde: number } | undefined>();
  const [problem, setProblem] = useState<string | undefined>();

  // A task may have several experiments (ABT-FR-08): the ones it already has do not hide it.
  const candidates = (tasks.data?.items ?? []).filter(
    (t) => t.status !== 'done' && t.status !== 'canceled',
  );
  // A task that came with `?task=` stays on offer even before the list answers.
  const chosen = candidates.find((t) => t.key === origin);

  const create = useMutation({
    mutationFn: (body: CreateBody) => createExperiment(body),
    onSuccess: (created) => {
      notify({ title: `${created.key} created as a draft` });
      // The new draft is a different route, so the frame remounts and this dialog goes with it.
      void navigate({ to: '/ab/$ref', params: { ref: created.key }, search: { tab: 'drafts' } });
    },
    onError: (error) => {
      setProblem(errorText(error));
    },
  });

  const submit = (event: SubmitEvent): void => {
    event.preventDefault();
    if (origin === '') {
      setProblem('Pick the task where this test was proposed. Every test needs one.');
      return;
    }
    const free = metric === FREE_TEXT_METRIC;
    if (free && freeMetric.trim() === '') {
      setProblem('Name the metric you will enter by hand.');
      return;
    }
    setProblem(undefined);
    const catalog = metrics.data?.items.find((m) => m.key === metric);
    const body: CreateBody = {
      origin_task: origin,
      title: title.trim() || chosen?.title || origin,
      surface,
      ...(hypothesis.trim() === '' ? {} : { hypothesis: hypothesis.trim() }),
      ...(property === '' ? {} : { property }),
      ...(unit === '' ? {} : { unit_type: unit as 'visitor' | 'user' | 'account' }),
      ...(free ? { results_mode: 'manual' as const } : {}),
      ...(free
        ? { metrics: [{ name: freeMetric.trim(), role: 'primary' as const }] }
        : catalog
          ? {
              metrics: [
                { key: catalog.key, version: catalog.current_version, role: 'primary' as const },
              ],
            }
          : {}),
      ...(plan
        ? { planned_units_per_arm: plan.result.units_per_arm[0] ?? 0, mde_rel: plan.mde }
        : {}),
    };
    create.mutate(body);
  };

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <form onSubmit={submit} noValidate>
          <DialogHeader>
            <DialogTitle>New A/B test</DialogTitle>
            <DialogDescription>
              Every test starts from the task where it was proposed.
            </DialogDescription>
          </DialogHeader>
          <DialogBody className="flex flex-col gap-3">
            <Field label="Proposed in task">
              {(id) => (
                <>
                  <select
                    id={id}
                    className={SELECT_CLASS}
                    value={origin}
                    onChange={(ev) => {
                      setOrigin(ev.target.value);
                    }}
                  >
                    <option value="">Choose a task…</option>
                    {origin !== '' && !chosen ? <option value={origin}>{origin}</option> : null}
                    {candidates.map((t) => (
                      <option key={t.key} value={t.key}>
                        {`${t.key} · ${t.title}`}
                      </option>
                    ))}
                  </select>
                  {tasksOn && tasks.isSuccess && candidates.length === 0 && origin === '' ? (
                    <p role="status" className="m-0 mt-1.5 text-[12.5px] text-fg-3">
                      There is no open A/B test task yet. A test starts from a task of the type A/B
                      test: create one, then come back here.{' '}
                      <Link
                        to="/tasks"
                        search={{ new: 1, type: 'ab' }}
                        className="text-accent-ink hover:underline"
                      >
                        New A/B test task
                      </Link>
                    </p>
                  ) : null}
                </>
              )}
            </Field>
            <Field label="Name">
              {(id) => (
                <Input
                  id={id}
                  value={title}
                  placeholder="What are you changing?"
                  maxLength={200}
                  onChange={(ev) => {
                    setTitle(ev.target.value);
                  }}
                />
              )}
            </Field>
            <Field label="Hypothesis">
              {(id) => (
                <Textarea
                  id={id}
                  rows={3}
                  value={hypothesis}
                  placeholder="If we change X, metric Y moves, because Z"
                  onChange={(ev) => {
                    setHypothesis(ev.target.value);
                  }}
                />
              )}
            </Field>
            <div className={GRID2}>
              <Field label="Primary metric">
                {(id) => (
                  <select
                    id={id}
                    className={SELECT_CLASS}
                    value={metric}
                    onChange={(ev) => {
                      setMetric(ev.target.value);
                    }}
                  >
                    <option value="">Choose later</option>
                    {(metrics.data?.items ?? []).map((m) => (
                      <option key={m.key} value={m.key}>
                        {m.name}
                      </option>
                    ))}
                    <option value={FREE_TEXT_METRIC}>Other: I enter the results by hand</option>
                  </select>
                )}
              </Field>
              {metric === FREE_TEXT_METRIC ? (
                <Field label="Metric name">
                  {(id) => (
                    <Input
                      id={id}
                      value={freeMetric}
                      maxLength={200}
                      placeholder="Support tickets per account"
                      onChange={(ev) => {
                        setFreeMetric(ev.target.value);
                      }}
                    />
                  )}
                </Field>
              ) : null}
              <Field label="Where">
                {(id) => (
                  <select
                    id={id}
                    className={SELECT_CLASS}
                    value={surface}
                    onChange={(ev) => {
                      setSurface(ev.target.value === 'product' ? 'product' : 'web');
                    }}
                  >
                    <option value="web">Web</option>
                    <option value="product">Product</option>
                  </select>
                )}
              </Field>
              {properties.data ? (
                <Field label="Property">
                  {(id) => (
                    <select
                      id={id}
                      className={SELECT_CLASS}
                      value={property}
                      onChange={(ev) => {
                        setProperty(ev.target.value);
                      }}
                    >
                      <option value="">Choose later</option>
                      {properties.data.items.map((p) => (
                        <option key={p.slug} value={p.slug}>
                          {p.name}
                        </option>
                      ))}
                    </select>
                  )}
                </Field>
              ) : null}
              <Field label="Unit" hint="Who is randomized. Visitors for web, users for product.">
                {(id) => (
                  <select
                    id={id}
                    className={SELECT_CLASS}
                    value={unit}
                    onChange={(ev) => {
                      setUnit(ev.target.value);
                    }}
                  >
                    <option value="">
                      {surface === 'web' ? 'Visitor (default)' : 'User (default)'}
                    </option>
                    {UNITS.map(([value, label]) => (
                      <option key={value} value={value}>
                        {label}
                      </option>
                    ))}
                  </select>
                )}
              </Field>
            </div>
            <div className="flex flex-col gap-2 border-t border-line pt-3">
              <b className="text-[13px]">How long will it take?</b>
              <PowerCalculator
                arms={2}
                metric={planMetric}
                buttonLabel="Calculate"
                onResult={(result, mde) => {
                  setPlan({ result, mde });
                }}
              />
            </div>
            <ErrorLine message={problem} />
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
      </DialogContent>
    </Dialog>
  );
}
