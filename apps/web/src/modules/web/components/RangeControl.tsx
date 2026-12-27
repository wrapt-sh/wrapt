import {
  Button,
  Input,
  Popover,
  PopoverContent,
  PopoverTitle,
  PopoverTrigger,
  SegmentedControl,
} from '@wrapt/ui';
import { useId, useState } from 'react';
import { fmtDate, todayIso, type ReportState } from '../report';

const OPTIONS = [
  { value: '7', label: '7 days' },
  { value: '30', label: '30 days' },
  { value: '90', label: '90 days' },
  { value: 'custom', label: 'Custom' },
];

/** The mockup's `7 days | 30 days | 90 days`, plus Custom: a popover with the first and last day. */
export function RangeControl({
  state,
  onChange,
}: {
  state: ReportState;
  onChange: (next: ReportState) => void;
}) {
  const [open, setOpen] = useState(false);
  const [from, setFrom] = useState('');
  const [to, setTo] = useState('');
  const [error, setError] = useState<string>();
  const today = todayIso();
  const id = useId();

  function apply(): void {
    if (from === '' || to === '') {
      setError('Choose both days.');
    } else if (from > to) {
      setError('From must be on or before To.');
    } else if (to > today) {
      setError('To must not be in the future.');
    } else {
      setError(undefined);
      setOpen(false);
      onChange({ ...state, range: 'custom', from, to });
    }
  }

  return (
    <span className="relative inline-flex">
      <SegmentedControl
        label="Date range"
        value={String(state.range)}
        options={OPTIONS}
        onValueChange={(value) => {
          if (value === 'custom') {
            setFrom(state.from ?? '');
            setTo(state.to ?? today);
            setError(undefined);
            setOpen(true);
          } else {
            setOpen(false);
            onChange({
              range: Number(value) as 7 | 30 | 90,
              compare: state.compare,
              filters: state.filters,
            });
          }
        }}
      />
      <Popover open={open} onOpenChange={setOpen}>
        <PopoverTrigger
          nativeButton={false}
          render={<span aria-hidden="true" className="pointer-events-none absolute inset-0" />}
          tabIndex={-1}
        />
        <PopoverContent align="end" aria-label="Custom range">
          <PopoverTitle>Custom range</PopoverTitle>
          <form
            className="flex flex-col gap-2"
            onSubmit={(event) => {
              event.preventDefault();
              apply();
            }}
          >
            <div className="flex flex-col gap-1">
              <label htmlFor={`${id}-from`} className="text-sm font-medium text-fg-2">
                From
              </label>
              <Input
                id={`${id}-from`}
                type="date"
                value={from}
                max={today}
                onChange={(event) => {
                  setFrom(event.target.value);
                }}
              />
            </div>
            <div className="flex flex-col gap-1">
              <label htmlFor={`${id}-to`} className="text-sm font-medium text-fg-2">
                To
              </label>
              <Input
                id={`${id}-to`}
                type="date"
                value={to}
                max={today}
                onChange={(event) => {
                  setTo(event.target.value);
                }}
              />
            </div>
            {error ? (
              <p role="alert" className="text-xs text-bad-ink">
                {error}
              </p>
            ) : null}
            <div className="flex justify-end gap-2">
              <Button
                type="button"
                size="sm"
                onClick={() => {
                  setOpen(false);
                }}
              >
                Cancel
              </Button>
              <Button type="submit" size="sm" variant="primary">
                Apply
              </Button>
            </div>
          </form>
        </PopoverContent>
      </Popover>
      {state.range === 'custom' && state.from && state.to ? (
        <span className="sr-only">
          {fmtDate(state.from)} to {fmtDate(state.to)}
        </span>
      ) : null}
    </span>
  );
}
