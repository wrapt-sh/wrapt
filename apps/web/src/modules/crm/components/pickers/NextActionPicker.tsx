import { Button, PickerList, type PickerOption } from '@wrapt/ui';
import { useEffect, useMemo, useRef, useState } from 'react';
import { addDays, todayIso } from '../../format';
import type { NextActionKind } from '../../types';
import type { PickerBaseProps } from './picker-types';

export interface NextActionChoice {
  kind: NextActionKind;
  /** `YYYY-MM-DD`. */
  due: string;
}

export interface NextActionPickerProps extends PickerBaseProps {
  /** The deal has a next action: "Mark done" is offered. */
  hasCurrent: boolean;
  /** A kind and a day to set, or `'done'` to complete the current action. */
  onPick: (choice: NextActionChoice | 'done') => void;
  /** Today as `YYYY-MM-DD`; the viewer's today when omitted. */
  today?: string | undefined;
  /** Offer "Pick a date…": any day, with a kind (the Properties row; the menu keeps the presets). */
  allowCustom?: boolean | undefined;
}

const KINDS: readonly { kind: NextActionKind; label: string }[] = [
  { kind: 'follow_up', label: 'Follow-up' },
  { kind: 'meeting', label: 'Meeting' },
];
const PRESETS: readonly { label: string; days: number }[] = [
  { label: 'Tomorrow', days: 1 },
  { label: 'In 3 days', days: 3 },
  { label: 'Next week', days: 7 },
];
const DONE = 'done';
const CUSTOM = 'custom';

/**
 * A kind and a day in one list, the presets of the next-action control. Pure UI: the host calls
 * `setNextAction` or `completeNextAction`.
 */
export function NextActionPicker({
  hasCurrent,
  onPick,
  today,
  allowCustom = false,
  focusOnOpen,
  onBack,
  onEscape,
}: NextActionPickerProps) {
  const [custom, setCustom] = useState(false);
  const options = useMemo<PickerOption[]>(
    () => [
      ...KINDS.flatMap(({ kind, label }) =>
        PRESETS.map((preset) => ({
          value: `${kind}:${String(preset.days)}`,
          label: `${label} · ${preset.label}`,
        })),
      ),
      ...(allowCustom ? [{ value: CUSTOM, label: 'Pick a date…', keywords: 'custom day' }] : []),
      ...(hasCurrent ? [{ value: DONE, label: 'Mark done', keywords: 'complete' }] : []),
    ],
    [hasCurrent, allowCustom],
  );
  if (custom)
    return (
      <CustomDate
        today={today ?? todayIso()}
        onPick={onPick}
        onBack={() => {
          setCustom(false);
        }}
        onEscape={onEscape}
      />
    );
  return (
    <PickerList
      label="Next action…"
      options={options}
      selected={[]}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={(value) => {
        if (value === CUSTOM) {
          setCustom(true);
          return;
        }
        if (value === DONE) {
          onPick('done');
          return;
        }
        const [kind, days] = value.split(':');
        onPick({
          kind: kind === 'meeting' ? 'meeting' : 'follow_up',
          due: addDays(today ?? todayIso(), Number(days)),
        });
      }}
    />
  );
}

/** A kind and any day from today on: the date field, Follow-up or Meeting, and Set. */
function CustomDate({
  today,
  onPick,
  onBack,
  onEscape,
}: {
  today: string;
  onPick: (choice: NextActionChoice) => void;
  onBack: () => void;
  onEscape: (() => void) | undefined;
}) {
  const [kind, setKind] = useState<NextActionKind>('follow_up');
  const [due, setDue] = useState('');
  const field = useRef<HTMLInputElement>(null);
  useEffect(() => {
    field.current?.focus();
  }, []);
  return (
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- Escape leaves the form, like the list.
    <form
      aria-label="Pick a date"
      className="flex flex-col gap-2 p-2"
      onSubmit={(event) => {
        event.preventDefault();
        if (due !== '') onPick({ kind, due });
      }}
      onKeyDown={(event) => {
        if (event.key === 'Escape' && onEscape) {
          event.stopPropagation();
          onEscape();
        }
      }}
    >
      <div role="radiogroup" aria-label="Kind" className="flex items-center gap-3 text-md">
        {KINDS.map((k) => (
          <label key={k.kind} className="flex items-center gap-1.5">
            <input
              type="radio"
              name="next-action-kind"
              checked={kind === k.kind}
              onChange={() => {
                setKind(k.kind);
              }}
            />
            {k.label}
          </label>
        ))}
      </div>
      <input
        ref={field}
        type="date"
        aria-label="Date"
        value={due}
        min={today}
        onChange={(event) => {
          setDue(event.target.value);
        }}
        className="h-control rounded-sm border border-line-control bg-surface px-2 text-md text-fg"
      />
      <div className="flex items-center justify-end gap-2">
        <Button type="button" size="sm" variant="ghost" onClick={onBack}>
          Back
        </Button>
        <Button type="submit" size="sm" variant="primary" disabled={due === ''}>
          Set
        </Button>
      </div>
    </form>
  );
}
