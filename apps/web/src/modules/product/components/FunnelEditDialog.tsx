import {
  Button,
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
  Input,
} from '@wrapt/ui';
import { useQuery } from '@tanstack/react-query';
import { useId, useState } from 'react';
import { catalogEventsQuery, invalidateProduct } from '../api';
import { MAX_WINDOW_MINUTES, durationMinutes, rangeDays, selectorKey } from '../insight';
import type { EventSelector, FunnelQuery, QueryFilter, SavedInsight } from '../types';
import { Choice, Field } from './insight-parts';
import { SaveFooter, SaveProblems, useInsightSave } from './InsightSave';

const ORDERS = [
  { value: 'ordered', label: 'In order' },
  { value: 'strict', label: 'Strictly in order' },
  { value: 'any_order', label: 'Any order after the first step' },
] as const;
const UNITS = [
  { value: 'account', label: 'Workspace' },
  { value: 'user', label: 'User' },
  { value: 'visitor', label: 'Visitor' },
] as const;
const WINDOW_UNITS = [
  { value: 'm', label: 'minutes' },
  { value: 'h', label: 'hours' },
  { value: 'd', label: 'days' },
] as const;
type WindowUnit = (typeof WINDOW_UNITS)[number]['value'];

const MIN_STEPS = 2;
const MAX_STEPS = 10;
const FACTOR: Record<WindowUnit, number> = { m: 1, h: 60, d: 1440 };

interface StepRow {
  key: number;
  /** The selector the step had, kept when the choice is left alone (several events, filters). */
  original: EventSelector | undefined;
  filters: QueryFilter[] | undefined;
  value: string;
}

export function windowParts(window: string): { count: string; unit: WindowUnit } {
  const minutes = durationMinutes(window) ?? 0;
  if (minutes > 0 && minutes % 1440 === 0) return { count: String(minutes / 1440), unit: 'd' };
  if (minutes > 0 && minutes % 60 === 0) return { count: String(minutes / 60), unit: 'h' };
  return { count: String(minutes || ''), unit: 'm' };
}

/** The first problem of a window typed as count and unit, or `undefined` when it is valid. */
export function windowProblem(count: string, unit: WindowUnit): string | undefined {
  const n = Number(count);
  if (count.trim() === '' || !Number.isInteger(n) || n < 1) return 'Use a whole number.';
  const minutes = n * FACTOR[unit];
  return minutes > MAX_WINDOW_MINUTES ? 'The window is at most 90 days.' : undefined;
}

function Form({
  insight: current,
  query,
  canEdit,
  onClose,
  onSaved,
  onReload,
}: {
  insight: SavedInsight;
  query: FunnelQuery;
  canEdit: boolean;
  onClose: () => void;
  onSaved: (saved: SavedInsight) => void;
  onReload: () => void;
}) {
  const id = useId();
  // The insight as it was when the form opened: its version is the `If-Match` of the save, so a
  // change someone else made shows as a stale version instead of being overwritten.
  const [insight] = useState(current);
  const events = useQuery(catalogEventsQuery());
  const [name, setName] = useState(canEdit ? insight.name : `${insight.name} (copy)`);
  const [next, setNext] = useState(query.steps.length + 1);
  const [steps, setSteps] = useState<StepRow[]>(
    query.steps.map((s, i) => ({
      key: i,
      original: s.event,
      filters: s.filters,
      value: selectorKey(s.event),
    })),
  );
  const start = windowParts(query.window);
  const [count, setCount] = useState(start.count);
  const [windowUnit, setWindowUnit] = useState<WindowUnit>(start.unit);
  const [unit, setUnit] = useState<string>(query.unit);
  const [order, setOrder] = useState<string>(query.order);
  const fixed = 'from' in query.range;
  const [days, setDays] = useState(String(rangeDays(query.range) ?? 30));
  const [errors, setErrors] = useState<Record<string, string>>({});
  const { problem, busy, save, clear } = useInsightSave(insight, onSaved);
  const fields = problem?.fields ?? new Map<string, string>();

  const known = (events.data ?? []).map((e) => e.event).sort((a, b) => a.localeCompare(b));
  const optionsFor = (row: StepRow) => {
    const all = row.value === '' || known.includes(row.value) ? known : [...known, row.value];
    return [
      ...(row.value === '' ? [{ value: '', label: 'Choose an event' }] : []),
      ...all.map((e) => ({ value: e, label: e })),
    ];
  };

  const submit = (asNew: boolean): void => {
    clear();
    const found: Record<string, string> = {};
    if (steps.length < MIN_STEPS || steps.length > MAX_STEPS)
      found['steps'] = 'A funnel needs 2 to 10 steps.';
    else if (steps.some((s) => s.value === '')) found['steps'] = 'Choose an event for every step.';
    const w = windowProblem(count, windowUnit);
    if (w) found['window'] = w;
    const d = Number(days);
    if (!fixed && (!Number.isInteger(d) || d < 1 || d > 365)) found['range'] = 'Use 1 to 365 days.';
    const trimmed = name.trim();
    if (trimmed === '' || trimmed.length > 120) found['name'] = 'Use 1 to 120 characters.';
    setErrors(found);
    if (Object.keys(found).length > 0) return;
    const body: FunnelQuery = {
      ...query,
      steps: steps.map((s) => ({
        event: s.value === selectorKey(s.original ?? '') && s.original ? s.original : s.value,
        ...(s.filters && s.filters.length > 0 ? { filters: s.filters } : {}),
      })),
      window: `${count}${windowUnit}`,
      unit: unit as FunnelQuery['unit'],
      order: order as FunnelQuery['order'],
      range: fixed ? query.range : { last: `${String(d)}d` },
    };
    const label = asNew && trimmed === insight.name ? `${trimmed} (copy)`.slice(0, 120) : trimmed;
    save({ name: label, query: { ...body, kind: 'funnel' as const }, asNew });
  };

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        submit(!canEdit);
      }}
    >
      <DialogHeader>
        <DialogTitle className="text-[16px]">Edit funnel</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          {canEdit
            ? 'Changes apply to everyone who opens this funnel.'
            : 'You can save your changes as a new funnel.'}
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        <SaveProblems problem={problem} onReload={onReload} />
        <Field label="Name" id={`${id}-name`} error={fields.get('/name') ?? errors['name']}>
          <Input
            id={`${id}-name`}
            value={name}
            onChange={(e) => {
              setName(e.target.value);
            }}
          />
        </Field>
        <fieldset className="m-0 flex min-w-0 flex-col gap-2 border-0 p-0">
          <legend className="mb-1 p-0 text-sm font-medium text-fg-2">Steps</legend>
          {steps.map((row, i) => (
            <div key={row.key} className="flex items-center gap-2">
              <span className="w-5 shrink-0 text-right text-sm text-fg-3 tabular-nums">
                {i + 1}
              </span>
              <Choice
                label={`Step ${String(i + 1)} event`}
                value={row.value}
                options={optionsFor(row)}
                onChange={(value) => {
                  setSteps((rows) => rows.map((r) => (r.key === row.key ? { ...r, value } : r)));
                }}
              />
              <Button
                type="button"
                size="sm"
                aria-label={`Remove step ${String(i + 1)}`}
                onClick={() => {
                  setSteps((rows) => rows.filter((r) => r.key !== row.key));
                }}
              >
                Remove
              </Button>
            </div>
          ))}
          {(fields.get('/query/steps') ?? errors['steps']) ? (
            <p role="alert" className="text-xs text-bad-ink">
              {fields.get('/query/steps') ?? errors['steps']}
            </p>
          ) : null}
          <div>
            <Button
              type="button"
              size="sm"
              disabled={steps.length >= MAX_STEPS}
              onClick={() => {
                setSteps((rows) => [
                  ...rows,
                  { key: next, original: undefined, filters: undefined, value: '' },
                ]);
                setNext((n) => n + 1);
              }}
            >
              Add step
            </Button>
          </div>
        </fieldset>
        <div className="grid grid-cols-2 gap-3">
          <Field
            label="Window"
            id={`${id}-window`}
            hint="From the first step. One minute to 90 days."
            error={fields.get('/query/window') ?? errors['window']}
          >
            <div className="flex gap-2">
              <Input
                id={`${id}-window`}
                inputMode="numeric"
                value={count}
                onChange={(e) => {
                  setCount(e.target.value);
                }}
              />
              <Choice
                label="Window unit"
                value={windowUnit}
                options={WINDOW_UNITS}
                onChange={setWindowUnit}
                className="w-28"
              />
            </div>
          </Field>
          <Field
            label="Entry range, days"
            id={`${id}-range`}
            error={fields.get('/query/range') ?? errors['range']}
          >
            {fixed ? (
              <p className="text-sm text-fg-3">A fixed range, kept as it is.</p>
            ) : (
              <Input
                id={`${id}-range`}
                inputMode="numeric"
                value={days}
                onChange={(e) => {
                  setDays(e.target.value);
                }}
              />
            )}
          </Field>
          <Field label="Unit" id={`${id}-unit`}>
            <Choice label="Unit" value={unit} options={UNITS} onChange={setUnit} />
          </Field>
          <Field label="Order" id={`${id}-order`}>
            <Choice label="Order" value={order} options={ORDERS} onChange={setOrder} />
          </Field>
        </div>
      </DialogBody>
      <SaveFooter canEdit={canEdit} busy={busy} onCancel={onClose} onSave={submit} />
    </form>
  );
}

/** The funnel editor (PA-FR-30): 2 to 10 steps, window, unit, order and range. */
export function FunnelEditDialog({
  open,
  insight,
  query,
  canEdit,
  onClose,
  onSaved,
}: {
  open: boolean;
  insight: SavedInsight;
  query: FunnelQuery;
  canEdit: boolean;
  onClose: () => void;
  onSaved: (saved: SavedInsight) => void;
}) {
  const [nonce, setNonce] = useState(0);
  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        if (!next) onClose();
      }}
    >
      <DialogContent>
        <Form
          key={`${insight.id}:${String(nonce)}`}
          insight={insight}
          query={query}
          canEdit={canEdit}
          onClose={onClose}
          onSaved={onSaved}
          onReload={() => {
            void invalidateProduct().then(() => {
              setNonce((n) => n + 1);
            });
          }}
        />
      </DialogContent>
    </Dialog>
  );
}
