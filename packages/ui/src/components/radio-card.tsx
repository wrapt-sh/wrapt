import { useId, useRef, type KeyboardEvent, type ReactNode } from 'react';
import { cn } from '../lib/cn';

export interface RadioCardOption<T extends string = string> {
  value: T;
  /** The card's name; it is also the radio's accessible name. */
  title: ReactNode;
  /** One or two lines under the title. */
  description?: ReactNode;
  /** A leading glyph, decorative. */
  icon?: ReactNode;
  /** Shows the badge next to the title. */
  recommended?: boolean;
  /** The badge text; "Recommended" when absent. */
  recommendedLabel?: string;
  /** A small neutral tag in the title row, for example "Not available here". */
  tag?: ReactNode;
  disabled?: boolean;
  /** Why the card is disabled: shown on the card and read as its description. */
  disabledReason?: string;
}

export interface RadioCardGroupProps<T extends string = string> {
  options: readonly RadioCardOption<T>[];
  /** The chosen value; `null` while nothing is chosen. */
  value: T | null;
  onValueChange: (value: T) => void;
  /** The accessible name of the group. */
  label: string;
  /** Cards per row from the medium width up (default 2); one column below. */
  columns?: 1 | 2 | 3;
  className?: string;
}

const COLUMNS = { 1: 'md:grid-cols-1', 2: 'md:grid-cols-2', 3: 'md:grid-cols-3' } as const;

/**
 * A choice among a few cards (the mockup's `.ob-opt`). It is a radio group: the chosen card is the
 * one tab stop (the first enabled card while nothing is chosen), the arrow keys move to the next
 * enabled card and choose it, Home and End go to the first and the last. A disabled card stays on
 * the page with its reason.
 */
export function RadioCardGroup<T extends string = string>({
  options,
  value,
  onValueChange,
  label,
  columns = 2,
  className,
}: RadioCardGroupProps<T>) {
  const group = useRef<HTMLDivElement>(null);
  const prefix = useId();
  const enabled = options.filter((o) => o.disabled !== true);
  const chosen = enabled.some((o) => o.value === value) ? value : null;
  const tabStop = chosen ?? enabled[0]?.value ?? null;

  // The radios carry the keyboard handling: each one is a focusable button, and only the tab stop
  // can have focus, so the arrow keys, Home and End are heard on the radio that has it.
  function onRadioKeyDown(event: KeyboardEvent<HTMLButtonElement>) {
    const keys = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'];
    if (!keys.includes(event.key)) return;
    const radios = Array.from(
      group.current?.querySelectorAll<HTMLButtonElement>('[role="radio"]:not([aria-disabled])') ??
        [],
    );
    if (radios.length === 0) return;
    const focused = radios.indexOf(event.currentTarget);
    let next: number;
    if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = radios.length - 1;
    else {
      const step = event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? -1 : 1;
      next = (focused + step + radios.length) % radios.length;
    }
    const target = radios[next];
    const picked = target?.dataset['value'];
    if (!target || picked === undefined) return;
    event.preventDefault();
    target.focus();
    onValueChange(picked as T);
  }

  return (
    <div
      ref={group}
      role="radiogroup"
      aria-label={label}
      data-slot="radio-card-group"
      className={cn('grid grid-cols-1 gap-2.5', COLUMNS[columns], className)}
    >
      {options.map((option, index) => {
        const on = option.value === chosen;
        const off = option.disabled === true;
        const reasonId = `${prefix}-${String(index)}-reason`;
        return (
          <button
            key={option.value}
            type="button"
            role="radio"
            aria-checked={on}
            aria-disabled={off || undefined}
            aria-describedby={off && option.disabledReason ? reasonId : undefined}
            tabIndex={option.value === tabStop ? 0 : -1}
            data-slot="radio-card"
            data-value={option.value}
            data-state={on ? 'checked' : 'unchecked'}
            onKeyDown={onRadioKeyDown}
            onClick={() => {
              if (!off) onValueChange(option.value);
            }}
            className={cn(
              'flex min-w-0 cursor-pointer flex-col items-start gap-1 rounded-lg border border-line bg-surface p-3 text-left text-md hover:border-line-2 focus-visible:[box-shadow:var(--ring-focus)]',
              on && 'border-accent bg-accent-soft shadow-[0_0_0_1px_var(--accent)]',
              off && 'cursor-default opacity-60 hover:border-line',
            )}
          >
            <span className="flex flex-wrap items-center gap-2 text-base font-medium text-fg">
              {option.icon ? (
                <span aria-hidden="true" className="inline-flex shrink-0 [&_svg]:size-4">
                  {option.icon}
                </span>
              ) : null}
              <span>{option.title}</span>
              {option.tag ? (
                <span
                  data-slot="radio-card-tag"
                  className="inline-flex h-4.5 items-center rounded-sm bg-sunken px-1.5 text-2xs font-medium text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]"
                >
                  {option.tag}
                </span>
              ) : null}
              {option.recommended === true && !off ? (
                <span
                  data-slot="radio-card-badge"
                  className="inline-flex h-4.5 items-center rounded-sm bg-accent-soft px-1.5 text-2xs font-medium text-accent-ink"
                >
                  {option.recommendedLabel ?? 'Recommended'}
                </span>
              ) : null}
            </span>
            {option.description ? (
              <span className="text-sm text-fg-2">{option.description}</span>
            ) : null}
            {off && option.disabledReason ? (
              <span id={reasonId} data-slot="radio-card-reason" className="text-sm text-fg-3">
                {option.disabledReason}
              </span>
            ) : null}
          </button>
        );
      })}
    </div>
  );
}
