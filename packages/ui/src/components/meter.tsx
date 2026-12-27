import type { ComponentProps } from 'react';
import { cn } from '../lib/cn';

export interface MeterProps extends Omit<ComponentProps<'div'>, 'children' | 'role'> {
  /** Percent used, 0-100 (clamped). `null` means not reported: the track shows without a fill. */
  value: number | null;
  /** The accessible name, for example "5-hour window". */
  label: string;
}

/** A 5 px usage bar (the mockup's `.meter`): warn colour above 60 %, bad colour above 90 %. */
export function Meter({ value, label, className, ...props }: MeterProps) {
  const clamped = value === null || Number.isNaN(value) ? null : Math.min(100, Math.max(0, value));
  const level =
    clamped === null ? undefined : clamped > 90 ? 'full' : clamped > 60 ? 'hot' : undefined;
  return (
    <div
      {...props}
      // A meter needs a value; without one the bar is a plain labelled image.
      role={clamped === null ? 'img' : 'meter'}
      aria-label={clamped === null ? `${label}: not reported` : label}
      aria-valuemin={clamped === null ? undefined : 0}
      aria-valuemax={clamped === null ? undefined : 100}
      aria-valuenow={clamped ?? undefined}
      data-slot="meter"
      data-level={level}
      className={cn(
        'h-1.25 overflow-hidden rounded-xs bg-sunken shadow-[inset_0_0_0_1px_var(--line)]',
        className,
      )}
    >
      {clamped === null ? null : (
        <i
          aria-hidden="true"
          style={{ width: `${String(clamped)}%` }}
          className={cn(
            'block h-full rounded-r-xs bg-s1',
            level === 'hot' && 'bg-warn',
            level === 'full' && 'bg-bad',
          )}
        />
      )}
    </div>
  );
}
