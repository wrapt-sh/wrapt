import {
  Button,
  Icon,
  Input,
  Popover,
  PopoverContent,
  PopoverTrigger,
  cn,
  type InputProps,
} from '@wrapt/ui';
import { ChevronRight } from 'lucide-react';
import { Fragment, useId, useState } from 'react';
import { PersonName, usePeopleLookup } from '@/shell/sdk';
import { peopleOptions, type Person } from '../model/people';
import { fieldOptions } from '../model/field-options';
import type { FieldDefDto, Json } from '../types';
import { QUIET_FIELD, TaskSelect } from './TaskSelect';

export type FieldErrors = Readonly<Record<string, string>>;
export const visibleFields = (fields: readonly FieldDefDto[], values: Record<string, Json>) =>
  fields
    .filter((field) => {
      const condition = fieldOptions(field.options).visible_if;
      return (
        !field.archived_at &&
        (!condition ||
          condition.in.some((v) => JSON.stringify(v) === JSON.stringify(values[condition.field])))
      );
    })
    .toSorted((a, b) => a.position - b.position);

export function validateDetails(
  fields: readonly FieldDefDto[],
  values: Record<string, Json>,
): Record<string, string> {
  const errors: Record<string, string> = {};
  for (const field of visibleFields(fields, values)) {
    const value = values[field.key];
    const options = fieldOptions(field.options);
    let error: string | undefined;
    if (
      field.required &&
      (value == null || value === '' || (Array.isArray(value) && value.length === 0))
    )
      error = 'This field is required.';
    else if (typeof value === 'string') {
      if (options.max_len != null && Array.from(value).length > options.max_len)
        error = `Use at most ${String(options.max_len)} characters.`;
      else if (options.max_lines != null && value.split('\n').length > options.max_lines)
        error = `Use at most ${String(options.max_lines)} lines.`;
    } else if (typeof value === 'number') {
      if (options.integer && !Number.isInteger(value)) error = 'Use a whole number.';
      else if (options.min != null && value < options.min)
        error = `Use a number at least ${String(options.min)}.`;
      else if (options.max != null && value > options.max)
        error = `Use a number at most ${String(options.max)}.`;
    }
    if (error) errors[`/custom/${field.key}`] = error;
  }
  return errors;
}

export function DetailsFields({
  fields,
  values,
  onChange,
  viewer,
  seen = [],
  errors = {},
  heading = false,
  rail,
}: {
  fields: readonly FieldDefDto[];
  values: Record<string, Json>;
  onChange: (key: string, value: Json) => void;
  viewer: Person;
  seen?: readonly (string | null | undefined)[];
  errors?: FieldErrors;
  heading?: boolean;
  /**
   * The task rail (mockup `tvTypeFields`): the heading is this text (the type's name), each field
   * is a label beside its value, and a control has no box until it is pointed at.
   */
  rail?: string | undefined;
}) {
  const shown = visibleFields(fields, values);
  const inRail = rail !== undefined;
  return (
    <details
      open
      className={inRail ? 'group/details' : 'space-y-3 rounded-md border border-line p-3'}
    >
      <summary
        className={cn(
          'cursor-pointer font-medium outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent',
          inRail
            ? 'mb-1 flex min-h-5 w-fit list-none items-center gap-1 rounded-xs text-sm text-fg-3 hover:text-fg max-md:mb-0 max-md:min-h-10 [&::-webkit-details-marker]:hidden'
            : 'text-md',
        )}
      >
        {inRail ? (
          <>
            <h3 className="font-medium">{rail}</h3>
            <Icon icon={ChevronRight} size={12} className="group-open/details:rotate-90" />
          </>
        ) : heading ? (
          <h2 className="inline text-lg font-semibold">Details</h2>
        ) : (
          'Details'
        )}
      </summary>
      {shown.map((field) => (
        <DetailField
          key={field.key}
          field={field}
          value={values[field.key] ?? null}
          onChange={(value) => {
            onChange(field.key, value);
          }}
          viewer={viewer}
          seen={seen}
          error={errors[`/custom/${field.key}`]}
          rail={inRail}
        />
      ))}
      {shown.length === 0 && (
        <p className="text-sm text-fg-2">No additional fields for this type.</p>
      )}
    </details>
  );
}

/** Text that needs more than the rail's value column: its label goes above it. */
const isLong = (field: FieldDefDto) => {
  const options = fieldOptions(field.options);
  return field.type === 'text' && ((options.max_lines ?? 1) > 1 || (options.max_len ?? 0) > 200);
};

function DetailField({
  field,
  value: serverValue,
  onChange: commit,
  viewer,
  seen,
  error,
  rail,
}: {
  field: FieldDefDto;
  value: Json;
  onChange: (value: Json) => void;
  viewer: Person;
  seen: readonly (string | null | undefined)[];
  error?: string | undefined;
  rail: boolean;
}) {
  const [draft, setDraft] = useState<{ value: Json; base: Json } | null>(null);
  const value = draft ? draft.value : serverValue;
  const same = (a: Json, b: Json) => JSON.stringify(a) === JSON.stringify(b);
  const changed = draft && !same(serverValue, draft.value) && !same(serverValue, draft.base);
  const onChange = (next: Json) => {
    setDraft({ value: next, base: draft ? draft.base : serverValue });
    commit(next);
  };
  const id = useId();
  const options = fieldOptions(field.options);
  const text = typeof value === 'string' ? value : '';
  const a11y = {
    id,
    required: field.required,
    'aria-invalid': Boolean(error),
    'aria-describedby': error ? `${id}-error` : undefined,
  };
  const appearance = rail ? ('rail' as const) : undefined;
  let control;
  if (field.type === 'user') {
    control = (
      <UserSelect
        id={id}
        label={field.label}
        value={text}
        viewer={viewer}
        seen={seen}
        error={error}
        appearance={appearance}
        onChange={(next) => {
          onChange(next || null);
        }}
      />
    );
  } else if (field.type === 'select') {
    const choices = [
      { value: '', label: 'Choose…' },
      ...(options.choices ?? []).map((v) => ({ value: v, label: v })),
      ...(text && !options.choices?.includes(text) ? [{ value: text, label: text }] : []),
    ];
    control = (
      <>
        <TaskSelect
          id={id}
          label={field.label}
          value={text}
          options={choices}
          error={error}
          appearance={appearance}
          onChange={(next) => {
            onChange(next || null);
          }}
        />
        {options.allow_other && (
          <FieldInput
            rail={rail}
            aria-label={`Other ${field.label}`}
            value={text}
            onChange={(e) => {
              onChange(e.target.value || null);
            }}
          />
        )}
      </>
    );
  } else if (field.type === 'multi_select') {
    const Choice = rail ? RailChoice : MultiChoice;
    control = (
      <Choice
        label={field.label}
        options={options.choices ?? []}
        values={Array.isArray(value) ? value.filter((v): v is string => typeof v === 'string') : []}
        allowOther={options.allow_other ?? false}
        onChange={onChange}
        error={error}
      />
    );
  } else if (field.type === 'checkbox') {
    control = (
      <input
        {...a11y}
        type="checkbox"
        checked={value === true}
        onChange={(e) => {
          onChange(e.target.checked);
        }}
        className={cn(
          'size-4 accent-primary focus-visible:outline-2 focus-visible:outline-accent',
          rail && 'mt-1.5',
        )}
      />
    );
  } else if (rail ? isLong(field) : field.type === 'text' && (options.max_lines ?? 1) > 1) {
    control = (
      <textarea
        {...a11y}
        rows={rail ? 1 : Math.min(options.max_lines ?? 3, 5)}
        placeholder={rail ? 'Add' : undefined}
        maxLength={options.max_len ?? undefined}
        value={text}
        onChange={(e) => {
          onChange(e.target.value || null);
        }}
        className={
          rail
            ? `${QUIET_FIELD} block field-sizing-content min-h-7 resize-none border py-1 leading-4.5 outline-none max-md:min-h-10 placeholder:text-fg-3 focus:border-accent aria-invalid:border-bad max-md:text-[16px]`
            : 'w-full rounded-sm border border-line-control bg-bg px-2.5 py-2 text-md outline-none focus-visible:ring-2 focus-visible:ring-focus-ring'
        }
      />
    );
  } else {
    control = (
      <FieldInput
        rail={rail}
        {...a11y}
        type={
          field.type === 'number'
            ? 'number'
            : field.type === 'date'
              ? 'date'
              : field.type === 'url'
                ? 'url'
                : 'text'
        }
        value={field.type === 'number' && typeof value === 'number' ? value : text}
        min={options.min ?? undefined}
        max={options.max ?? undefined}
        step={field.type === 'number' ? (options.integer ? 1 : 'any') : undefined}
        maxLength={options.max_len ?? undefined}
        placeholder={
          field.type === 'ref'
            ? options.prefixes?.map((p) => `${p}-…`).join(', ')
            : rail
              ? 'Add'
              : undefined
        }
        onChange={(e) => {
          onChange(
            field.type === 'number'
              ? e.target.value === ''
                ? null
                : Number(e.target.value)
              : e.target.value || null,
          );
        }}
      />
    );
  }
  return (
    <div
      data-detail-field={field.key}
      // The native details content box can reset inherited sizing to content-box.
      className={cn(
        'box-border',
        !rail
          ? 'space-y-1.5'
          : isLong(field)
            ? 'grid min-w-0'
            : cn(
                'grid min-h-7 grid-cols-[88px_minmax(0,1fr)] *:not-[label]:col-start-2',
                field.type === 'multi_select' ? 'items-start' : 'items-center',
              ),
      )}
      onFocusCapture={() => {
        if (!draft) setDraft({ value: serverValue, base: serverValue });
      }}
      onBlurCapture={(event) => {
        if (
          !event.currentTarget.contains(event.relatedTarget) &&
          draft &&
          same(serverValue, draft.value)
        )
          setDraft(null);
      }}
    >
      <label
        htmlFor={id}
        title={rail ? field.label : undefined}
        className={
          rail
            ? cn(
                'truncate text-[12.5px] text-fg-3',
                isLong(field) ? 'leading-5.5' : 'pr-2 leading-7 max-md:leading-10',
              )
            : 'block text-sm font-medium text-fg-2'
        }
      >
        {field.label}
        {field.required && <span aria-hidden="true"> *</span>}
      </label>
      {control}
      {changed && (
        <div role="status" className="text-sm text-fg-2">
          <p>{field.label} changed while you were editing.</p>
          <Button
            size="sm"
            onClick={() => {
              setDraft({ value: serverValue, base: serverValue });
            }}
          >
            Use new {field.label}:{' '}
            {field.type === 'user' && typeof serverValue === 'string' ? (
              <PersonName userId={serverValue} />
            ) : typeof serverValue === 'string' ? (
              serverValue
            ) : (
              JSON.stringify(serverValue)
            )}
          </Button>
        </div>
      )}
      {error && (
        <p id={`${id}-error`} role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      )}
    </div>
  );
}

/** An input as the host draws it: boxed in a dialog, quiet in the task rail. */
function FieldInput({ rail, className, ...props }: InputProps & { rail: boolean }) {
  const empty = props.value === '' || props.value === undefined;
  return (
    <Input
      {...props}
      className={cn(
        rail && QUIET_FIELD,
        rail && 'h-7 text-ellipsis',
        // An empty native date shows its format, which is no value: until it has the focus it says
        // "Set date" (only where the browser lets the format be hidden, so never both).
        rail &&
          empty &&
          props.type === 'date' &&
          "not-focus:text-fg-3 supports-[selector(::-webkit-datetime-edit)]:not-focus:before:absolute supports-[selector(::-webkit-datetime-edit)]:not-focus:before:content-['Set_date'] [&:not(:focus)::-webkit-calendar-picker-indicator]:opacity-0 [&:not(:focus)::-webkit-datetime-edit]:opacity-0",
        className,
      )}
    />
  );
}

function UserSelect({
  viewer,
  seen,
  value,
  ...props
}: {
  viewer: Person;
  seen: readonly (string | null | undefined)[];
  value: string;
} & Omit<Parameters<typeof TaskSelect>[0], 'options' | 'value'>) {
  const ids = [...seen, value || null];
  const { people } = usePeopleLookup(ids);
  return (
    <TaskSelect
      {...props}
      value={value}
      options={peopleOptions(viewer, ids, people).map((person) => ({
        value: person.id ?? '',
        label: person.label,
      }))}
    />
  );
}

interface ChoiceProps {
  label: string;
  options: readonly string[];
  values: readonly string[];
  allowOther: boolean;
  onChange: (values: string[]) => void;
  error?: string | undefined;
}

/** `acme-example/billing` as `billing`: a chip names the repository, its tooltip the owner too. */
const chipText = (value: string) =>
  /^[\w.-]+\/[\w.-]+$/.test(value) ? value.slice(value.indexOf('/') + 1) : value;

/**
 * The rail's multi-select (mockup `.tv-v.chips`): the values as chips, edited in a popover with the
 * same checkboxes and "other" field. An unfinished "other" value survives closing the popover.
 */
function RailChoice(props: ChoiceProps) {
  const { label, values, error } = props;
  const [other, setOther] = useState('');
  return (
    <Popover>
      <PopoverTrigger
        aria-label={`${label}: ${values.length ? values.map(chipText).join(' ') : 'Add'}`}
        title={values.length ? values.join(', ') : undefined}
        aria-invalid={Boolean(error)}
        className={cn(
          QUIET_FIELD,
          'flex min-h-7 flex-wrap items-center gap-1 border py-0.75 max-md:min-h-10 text-left outline-none focus-visible:border-accent aria-invalid:border-bad data-popup-open:bg-hover',
          values.length === 0 && 'text-fg-3',
        )}
      >
        {values.length === 0
          ? 'Add'
          : values.map((value) => (
              <Fragment key={value}>
                {/* The space keeps the chips apart in the visible text the name must contain. */}{' '}
                <span
                  className={cn(
                    'h-5 max-w-full truncate rounded-[5px] border border-line-2 bg-surface px-1.5 text-[11.5px] leading-4.5',
                    chipText(value) !== value && 'font-mono text-[11px]',
                  )}
                >
                  {chipText(value)}
                </span>
              </Fragment>
            ))}
      </PopoverTrigger>
      <PopoverContent aria-label={label} side="left" align="start" className="w-64">
        <MultiChoice {...props} other={other} onOtherChange={setOther} column />
      </PopoverContent>
    </Popover>
  );
}

export function MultiChoice({
  label,
  options,
  values,
  allowOther,
  onChange,
  error,
  other: controlledOther,
  onOtherChange,
  column = false,
}: ChoiceProps & {
  /** The unfinished "other" value, when the host keeps it. */
  other?: string;
  onOtherChange?: (value: string) => void;
  /** One choice per line (a popover). */
  column?: boolean;
}) {
  const [ownOther, setOwnOther] = useState('');
  const other = controlledOther ?? ownOther;
  const setOther = onOtherChange ?? setOwnOther;
  return (
    <fieldset className="space-y-2" aria-invalid={Boolean(error)}>
      <legend className="sr-only">{label}</legend>
      <div className={column ? 'flex flex-col gap-2' : 'flex flex-wrap gap-3'}>
        {[...new Set([...options, ...values])].map((choice) => (
          <label key={choice} className="inline-flex items-center gap-2 text-md">
            <input
              type="checkbox"
              className="size-4 accent-primary focus-visible:outline-2 focus-visible:outline-accent"
              checked={values.includes(choice)}
              onChange={(e) => {
                onChange(
                  e.target.checked ? [...values, choice] : values.filter((v) => v !== choice),
                );
              }}
            />
            {choice}
          </label>
        ))}
      </div>
      {allowOther && (
        <div className="flex items-center gap-2">
          <Input
            aria-label={`Other ${label}`}
            value={other}
            onChange={(e) => {
              setOther(e.target.value);
            }}
          />
          <Button
            size="sm"
            disabled={!other.trim()}
            onClick={() => {
              onChange([...new Set([...values, other.trim()])]);
              setOther('');
            }}
          >
            Add {label}
          </Button>
        </div>
      )}
    </fieldset>
  );
}
