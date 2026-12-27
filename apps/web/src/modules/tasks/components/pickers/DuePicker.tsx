import { Button, Calendar, PickerList, type PickerOption } from '@wrapt/ui';
import { useState } from 'react';
import { useViewerZone } from '../../hooks/use-viewer-zone';
import { localDate } from '../../model/dates';
import type { TaskSummary } from '../../types';
import { dueChoices, dueHint } from './due-options';
import type { PickerBaseProps } from './picker-types';
import { useGuardedApply } from './use-guarded-apply';

export interface DuePickerProps extends PickerBaseProps {
  task: Pick<TaskSummary, 'due_date'>;
  /** The viewer's IANA time zone; "today" is computed in it. */
  zone: string;
  /** The clock, for tests and stories; defaults to now. */
  now?: Date | undefined;
}

const PICK = '__pick__';

/**
 * Quick due dates (Today, Tomorrow, Next Monday, In one week, No due date) and "Pick a date…",
 * which swaps the list for the month grid.
 */
export function DuePicker({
  task,
  zone,
  now,
  onApply,
  focusOnOpen,
  onBack,
  onEscape,
}: DuePickerProps) {
  const { apply, notice } = useGuardedApply(onApply);
  const [calendar, setCalendar] = useState(false);
  const clock = now ?? new Date();
  const choices = dueChoices(clock, zone);
  if (calendar) {
    return (
      <div
        role="presentation"
        className="flex flex-col gap-2 p-2"
        // Calendar navigation keys are the calendar's: the submenu would close on ArrowLeft.
        onKeyDown={(event) => {
          if (/^(Arrow|Page)|^(Home|End)$/.test(event.key)) event.stopPropagation();
        }}
      >
        <Calendar
          focusOnMount
          value={task.due_date ?? null}
          today={localDate(clock, zone)}
          onSelect={(due_date) => {
            apply({ due_date });
          }}
        />
        <Button
          size="sm"
          variant="ghost"
          onClick={() => {
            setCalendar(false);
          }}
        >
          Back
        </Button>
        {notice}
      </div>
    );
  }
  const options: PickerOption[] = [
    ...choices.map((c) => ({ value: c.value, label: c.label, hint: dueHint(c) })),
    { value: PICK, label: 'Pick a date…', keywords: 'calendar custom' },
  ];
  const current = choices.find((c) => c.date === (task.due_date ?? null))?.value;
  return (
    <PickerList
      label="Set due date to…"
      options={options}
      selected={current ? [current] : []}
      focusOnOpen={focusOnOpen}
      onBack={onBack}
      onEscape={onEscape}
      onPick={(value) => {
        if (value === PICK) {
          setCalendar(true);
          return;
        }
        const choice = choices.find((c) => c.value === value);
        if (choice) apply({ due_date: choice.date });
      }}
      footer={notice}
    />
  );
}

/** A `DuePicker` in the viewer's profile zone (needs the router's root context). */
export function ViewerDuePicker(props: Omit<DuePickerProps, 'zone'>) {
  return <DuePicker {...props} zone={useViewerZone()} />;
}
