import { useRef, type KeyboardEvent, type ReactNode } from 'react';
import { cn } from '../lib/cn';

export interface SegmentedOption<T extends string = string> {
  value: T;
  label: string;
  icon?: ReactNode;
  disabled?: boolean;
}

export interface SegmentedControlProps<T extends string = string> {
  options: readonly SegmentedOption<T>[];
  value: T;
  onValueChange: (value: T) => void;
  /** The accessible name of the group. */
  label: string;
  className?: string;
}

/** A group of toggle buttons (the mockup's `.seg`). Arrow keys, Home and End move focus. */
export function SegmentedControl<T extends string = string>({
  options,
  value,
  onValueChange,
  label,
  className,
}: SegmentedControlProps<T>) {
  const group = useRef<HTMLDivElement>(null);

  function onKeyDown(event: KeyboardEvent<HTMLDivElement>) {
    const keys = ['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'];
    if (!keys.includes(event.key)) return;
    const buttons = Array.from(
      group.current?.querySelectorAll<HTMLButtonElement>('button:not([disabled])') ?? [],
    );
    if (buttons.length === 0) return;
    const current = buttons.indexOf(document.activeElement as HTMLButtonElement);
    let next: number;
    if (event.key === 'Home') next = 0;
    else if (event.key === 'End') next = buttons.length - 1;
    else {
      const step = event.key === 'ArrowLeft' || event.key === 'ArrowUp' ? -1 : 1;
      next = (current + step + buttons.length) % buttons.length;
    }
    event.preventDefault();
    buttons[next]?.focus();
  }

  return (
    // The group only delegates arrow keys to its buttons; the buttons are the interactive elements.
    // eslint-disable-next-line jsx-a11y/no-noninteractive-element-interactions
    <div
      ref={group}
      role="group"
      aria-label={label}
      data-slot="segmented-control"
      onKeyDown={onKeyDown}
      className={cn(
        'inline-flex rounded-[7px] border border-line-2 bg-transparent p-0.5',
        className,
      )}
    >
      {options.map((option) => {
        const on = option.value === value;
        return (
          <button
            key={option.value}
            type="button"
            aria-pressed={on}
            disabled={option.disabled}
            onClick={() => {
              onValueChange(option.value);
            }}
            className={cn(
              'inline-flex h-5.5 cursor-pointer items-center gap-1.25 rounded-[5px] px-2.5 text-sm font-medium text-fg-2 hover:text-fg disabled:cursor-default disabled:opacity-50 [&_svg]:size-3.5 [&_svg]:shrink-0',
              on && 'bg-hover text-fg',
            )}
          >
            {option.icon}
            {option.label}
          </button>
        );
      })}
    </div>
  );
}
