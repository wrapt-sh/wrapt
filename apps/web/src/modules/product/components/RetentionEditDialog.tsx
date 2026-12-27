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
import {
  catalogDimensionsQuery,
  catalogEventsQuery,
  catalogMetricsQuery,
  invalidateProduct,
} from '../api';
import { operandText, operandType, parseOperand, rangeDays, selectorKey } from '../insight';
import type {
  EventSelector,
  QueryFilter,
  RetentionQuery,
  ReturnEvent,
  SavedInsight,
} from '../types';
import { Choice, Field } from './insight-parts';
import { SaveFooter, SaveProblems, useInsightSave } from './InsightSave';

const PERIODS = [
  { value: 'day', label: 'Day' },
  { value: 'week', label: 'Week' },
  { value: 'month', label: 'Month' },
] as const;
const MODES = [
  { value: 'bounded', label: 'Bounded: that period only' },
  { value: 'unbounded', label: 'Unbounded: that period or later' },
] as const;
const UNITS = [
  { value: 'account', label: 'Workspace' },
  { value: 'user', label: 'User' },
] as const;
const RETURNS = [
  { value: 'any', label: 'Any event' },
  { value: 'event', label: 'A specific event' },
  { value: 'metric', label: 'Active per a metric' },
] as const;
const OPS = [
  { value: 'eq', label: 'is' },
  { value: 'neq', label: 'is not' },
  { value: 'contains', label: 'contains' },
  { value: 'in', label: 'is one of' },
  { value: 'not_in', label: 'is none of' },
  { value: 'is_set', label: 'is set' },
  { value: 'is_not_set', label: 'is not set' },
] as const;
type Op = (typeof OPS)[number]['value'];
type ReturnKind = (typeof RETURNS)[number]['value'];

const MAX_PERIODS = 24;
const NO_VALUE: readonly string[] = ['is_set', 'is_not_set'];

interface FilterRow {
  key: number;
  field: string;
  op: Op;
  value: string;
  /** The filter as it was, kept when the row is untouched (an operator the editor lacks). */
  original: QueryFilter | undefined;
}

const returnKind = (r: ReturnEvent): ReturnKind =>
  'metric' in r ? 'metric' : 'event' in r ? 'event' : 'any';

function Form({
  insight: current,
  query,
  canEdit,
  onClose,
  onSaved,
  onReload,
}: {
  insight: SavedInsight;
  query: RetentionQuery;
  canEdit: boolean;
  onClose: () => void;
  onSaved: (saved: SavedInsight) => void;
  onReload: () => void;
}) {
  const id = useId();
  // The insight as it was when the form opened: its version is the `If-Match` of the save.
  const [insight] = useState(current);
  const events = useQuery(catalogEventsQuery());
  const metrics = useQuery(catalogMetricsQuery());
  const dimensions = useQuery(catalogDimensionsQuery());

  const [name, setName] = useState(canEdit ? insight.name : `${insight.name} (copy)`);
  const [cohort, setCohort] = useState(selectorKey(query.cohort ?? 'account_created'));
  const [next, setNext] = useState((query.cohort_filters ?? []).length);
  const [filters, setFilters] = useState<FilterRow[]>(
    (query.cohort_filters ?? []).map((f, key) => ({
      key,
      field: f.field,
      op: f.op as Op,
      value: operandText(f),
      original: f,
    })),
  );
  const ret = query.return;
  const [kind, setKind] = useState<ReturnKind>(returnKind(ret));
  const [returnEvent, setReturnEvent] = useState('event' in ret ? selectorKey(ret.event) : '');
  const [returnMetric, setReturnMetric] = useState('metric' in ret ? ret.metric : '');
  const [period, setPeriod] = useState<string>(query.period);
  const [mode, setMode] = useState<string>(query.mode);
  const [unit, setUnit] = useState<string>(query.unit);
  const [periods, setPeriods] = useState(String(query.periods));
  const fixed = 'from' in query.range;
  const [days, setDays] = useState(String(rangeDays(query.range) ?? 56));
  const [errors, setErrors] = useState<Record<string, string>>({});
  const { problem, busy, save, clear } = useInsightSave(insight, onSaved);
  const fields = problem?.fields ?? new Map<string, string>();

  const known = (events.data ?? []).map((e) => e.event).sort((a, b) => a.localeCompare(b));
  const eventOptions = (value: string) => [
    ...(value === '' ? [{ value: '', label: 'Choose an event' }] : []),
    ...(value === '' || known.includes(value) ? known : [...known, value]).map((e) => ({
      value: e,
      label: e,
    })),
  ];
  const metricOptions = [
    ...(returnMetric === '' ? [{ value: '', label: 'Choose a metric' }] : []),
    ...(metrics.data?.items ?? []).map((m) => ({ value: m.key, label: m.name })),
  ];
  if (returnMetric !== '' && !metricOptions.some((m) => m.value === returnMetric))
    metricOptions.push({ value: returnMetric, label: returnMetric });
  const fieldNames = (dimensions.data?.items ?? [])
    .filter((d) => d.kind !== 'event' || true)
    .map((d) => d.name);

  const operandOf = (row: FilterRow) =>
    parseOperand(operandType(row.field, dimensions.data?.items ?? []), row.op, row.value);
  const unchanged = (f: FilterRow): boolean =>
    f.original !== undefined &&
    f.original.field === f.field &&
    f.original.op === f.op &&
    operandText(f.original) === f.value;

  const valueOf = (row: FilterRow): unknown => {
    const r = operandOf(row);
    return r.ok ? r.value : row.value;
  };

  const submit = (asNew: boolean): void => {
    clear();
    const found: Record<string, string> = {};
    const n = Number(periods);
    if (!Number.isInteger(n) || n < 1 || n > MAX_PERIODS) found['periods'] = 'Use 1 to 24 periods.';
    const d = Number(days);
    if (!fixed && (!Number.isInteger(d) || d < 1 || d > 365)) found['range'] = 'Use 1 to 365 days.';
    if (cohort === '') found['cohort'] = 'Choose the cohort event.';
    if (kind === 'event' && returnEvent === '') found['return'] = 'Choose the return event.';
    if (kind === 'metric' && returnMetric === '') found['return'] = 'Choose a metric.';
    if (filters.some((f) => f.field.trim() === ''))
      found['filters'] = 'Name the property of every cohort filter.';
    else if (filters.some((f) => !NO_VALUE.includes(f.op) && f.value.trim() === ''))
      found['filters'] = 'Give a value for every cohort filter.';
    else {
      const wrong = filters.find(
        (f) => !NO_VALUE.includes(f.op) && !unchanged(f) && !operandOf(f).ok,
      );
      const result = wrong ? operandOf(wrong) : undefined;
      if (wrong && result && !result.ok)
        found['filters'] = `Use ${result.message} for ${wrong.field.trim()}.`;
    }
    const trimmed = name.trim();
    if (trimmed === '' || trimmed.length > 120) found['name'] = 'Use 1 to 120 characters.';
    setErrors(found);
    if (Object.keys(found).length > 0) return;

    const cohortFilters: QueryFilter[] = filters.map((f) =>
      unchanged(f) && f.original
        ? f.original
        : {
            field: f.field.trim(),
            op: f.op,
            ...(NO_VALUE.includes(f.op) ? {} : { value: valueOf(f) }),
          },
    );
    const keep = (value: string, original: EventSelector | undefined): EventSelector =>
      original && selectorKey(original) === value ? original : value;
    const nextReturn: ReturnEvent =
      kind === 'any'
        ? 'any_event' in ret
          ? ret
          : { any_event: true }
        : kind === 'metric'
          ? { metric: returnMetric }
          : {
              event: keep(returnEvent, 'event' in ret ? ret.event : undefined),
              ...('event' in ret && ret.filters ? { filters: ret.filters } : {}),
            };
    const body = {
      ...query,
      cohort: keep(cohort, query.cohort),
      cohort_filters: cohortFilters,
      return: nextReturn,
      period: period as RetentionQuery['period'],
      mode: mode as RetentionQuery['mode'],
      unit: unit as RetentionQuery['unit'],
      periods: n,
      range: fixed ? query.range : { last: `${String(d)}d` },
    };
    const label = asNew && trimmed === insight.name ? `${trimmed} (copy)`.slice(0, 120) : trimmed;
    save({ name: label, query: body, asNew });
  };

  const bad = (pointer: string, key: string) => fields.get(pointer) ?? errors[key];

  return (
    <form
      onSubmit={(e) => {
        e.preventDefault();
        submit(!canEdit);
      }}
    >
      <DialogHeader>
        <DialogTitle className="text-[16px]">Edit retention</DialogTitle>
        <DialogDescription className="text-sm text-fg-3">
          {canEdit
            ? 'Changes apply to everyone who opens this table.'
            : 'You can save your changes as a new retention table.'}
        </DialogDescription>
      </DialogHeader>
      <DialogBody>
        <SaveProblems problem={problem} onReload={onReload} />
        <Field label="Name" id={`${id}-name`} error={bad('/name', 'name')}>
          <Input
            id={`${id}-name`}
            value={name}
            onChange={(e) => {
              setName(e.target.value);
            }}
          />
        </Field>
        <Field
          label="Cohort event"
          id={`${id}-cohort`}
          hint="A unit joins the cohort of the period it first did this."
          error={bad('/query/cohort', 'cohort')}
        >
          <Choice
            label="Cohort event"
            value={cohort}
            options={eventOptions(cohort)}
            onChange={setCohort}
          />
        </Field>
        <fieldset className="m-0 flex min-w-0 flex-col gap-2 border-0 p-0">
          <legend className="mb-1 p-0 text-sm font-medium text-fg-2">Cohort filters</legend>
          <datalist id={`${id}-fields`}>
            {fieldNames.map((f) => (
              <option key={f} value={f} />
            ))}
          </datalist>
          {filters.map((row, i) => (
            <div key={row.key} className="flex items-center gap-2">
              <Input
                aria-label={`Filter ${String(i + 1)} property`}
                list={`${id}-fields`}
                placeholder="account.plan"
                value={row.field}
                onChange={(e) => {
                  setFilters((rows) =>
                    rows.map((r) => (r.key === row.key ? { ...r, field: e.target.value } : r)),
                  );
                }}
              />
              <Choice
                label={`Filter ${String(i + 1)} operator`}
                value={row.op}
                options={OPS}
                className="w-32"
                onChange={(op) => {
                  setFilters((rows) => rows.map((r) => (r.key === row.key ? { ...r, op } : r)));
                }}
              />
              <Input
                aria-label={`Filter ${String(i + 1)} value`}
                disabled={NO_VALUE.includes(row.op)}
                value={NO_VALUE.includes(row.op) ? '' : row.value}
                onChange={(e) => {
                  setFilters((rows) =>
                    rows.map((r) => (r.key === row.key ? { ...r, value: e.target.value } : r)),
                  );
                }}
              />
              <Button
                type="button"
                size="sm"
                aria-label={`Remove filter ${String(i + 1)}`}
                onClick={() => {
                  setFilters((rows) => rows.filter((r) => r.key !== row.key));
                }}
              >
                Remove
              </Button>
            </div>
          ))}
          {bad('/query/cohort_filters', 'filters') ? (
            <p role="alert" className="text-xs text-bad-ink">
              {bad('/query/cohort_filters', 'filters')}
            </p>
          ) : null}
          <div>
            <Button
              type="button"
              size="sm"
              onClick={() => {
                setFilters((rows) => [
                  ...rows,
                  { key: next, field: '', op: 'eq', value: '', original: undefined },
                ]);
                setNext((n) => n + 1);
              }}
            >
              Add filter
            </Button>
          </div>
        </fieldset>
        <div className="grid grid-cols-2 gap-3">
          <Field
            label="Counts as a return"
            id={`${id}-return`}
            error={bad('/query/return', 'return')}
          >
            <Choice label="Return" value={kind} options={RETURNS} onChange={setKind} />
          </Field>
          {kind === 'event' ? (
            <Field label="Return event" id={`${id}-return-event`}>
              <Choice
                label="Return event"
                value={returnEvent}
                options={eventOptions(returnEvent)}
                onChange={setReturnEvent}
              />
            </Field>
          ) : kind === 'metric' ? (
            <Field label="Metric" id={`${id}-return-metric`}>
              <Choice
                label="Return metric"
                value={returnMetric}
                options={metricOptions}
                onChange={setReturnMetric}
              />
            </Field>
          ) : (
            <span />
          )}
          <Field label="Period" id={`${id}-period`}>
            <Choice label="Period" value={period} options={PERIODS} onChange={setPeriod} />
          </Field>
          <Field
            label="Periods"
            id={`${id}-periods`}
            hint="1 to 24."
            error={bad('/query/periods', 'periods')}
          >
            <Input
              id={`${id}-periods`}
              inputMode="numeric"
              value={periods}
              onChange={(e) => {
                setPeriods(e.target.value);
              }}
            />
          </Field>
          <Field label="Mode" id={`${id}-mode`}>
            <Choice label="Mode" value={mode} options={MODES} onChange={setMode} />
          </Field>
          <Field label="Unit" id={`${id}-unit`}>
            <Choice label="Unit" value={unit} options={UNITS} onChange={setUnit} />
          </Field>
          <Field label="Cohort range, days" id={`${id}-range`} error={bad('/query/range', 'range')}>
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
        </div>
      </DialogBody>
      <SaveFooter canEdit={canEdit} busy={busy} onCancel={onClose} onSave={submit} />
    </form>
  );
}

/** The retention editor (PA-FR-34): cohort event and filters, the return event, period, mode, unit. */
export function RetentionEditDialog({
  open,
  insight,
  query,
  canEdit,
  onClose,
  onSaved,
}: {
  open: boolean;
  insight: SavedInsight;
  query: RetentionQuery;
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
