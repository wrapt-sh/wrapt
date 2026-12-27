import type { ComponentProps } from 'react';
import { cn } from '../lib/cn';

export const STATUS_VALUES = [
  'suggested',
  'backlog',
  'todo',
  'doing',
  'review',
  'done',
  'canceled',
] as const;
export type Status = (typeof STATUS_VALUES)[number];

// Static class names, so Tailwind can see every one of them.
const FILL: Record<Status, string> = {
  suggested: 'fill-st-backlog',
  canceled: 'fill-st-backlog',
  backlog: 'fill-st-backlog',
  todo: 'fill-st-todo',
  doing: 'fill-st-doing',
  review: 'fill-st-review',
  done: 'fill-st-done',
};
const STROKE: Record<Status, string> = {
  suggested: 'stroke-st-backlog',
  canceled: 'stroke-st-backlog',
  backlog: 'stroke-st-backlog',
  todo: 'stroke-st-todo',
  doing: 'stroke-st-doing',
  review: 'stroke-st-review',
  done: 'stroke-st-done',
};

export interface StatusGlyphProps extends Omit<ComponentProps<'svg'>, 'children'> {
  status: Status;
  /** The accessible name, for example "In progress". Required: colour and shape alone carry no name. */
  label: string;
  size?: number;
}

/**
 * Linear-style status circle (mockup `statusIcon`): dashed backlog, empty to-do, half in progress,
 * three-quarter review, checked done, dashed suggestion and crossed cancellation.
 * Geometry is in `viewBox` units.
 */
export function StatusGlyph({ status, label, size = 14, className, ...props }: StatusGlyphProps) {
  const ring = (
    <circle
      cx="7"
      cy="7"
      r="5.6"
      strokeWidth="1.5"
      strokeDasharray={
        status === 'backlog' ? '1.6 1.9' : status === 'suggested' ? '3 2' : undefined
      }
      className={cn('fill-none', STROKE[status])}
    />
  );
  return (
    <svg
      data-slot="status-glyph"
      role="img"
      aria-label={label}
      width={size}
      height={size}
      viewBox="0 0 14 14"
      className={cn('shrink-0', className)}
      {...props}
    >
      <title>{label}</title>
      {status === 'done' ? (
        <>
          <circle cx="7" cy="7" r="6.3" className={FILL[status]} />
          <path
            d="M4.5 7.2 6.3 9 9.6 5.3"
            strokeWidth="1.5"
            strokeLinecap="round"
            strokeLinejoin="round"
            className="fill-none stroke-on-glyph"
          />
        </>
      ) : (
        ring
      )}
      {status === 'doing' && <path d="M7 7V3.6A3.4 3.4 0 0 1 7 10.4Z" className={FILL[status]} />}
      {status === 'review' && <path d="M7 7V3.6A3.4 3.4 0 1 1 3.6 7Z" className={FILL[status]} />}
      {status === 'canceled' && (
        <path
          d="M3.1 10.9 10.9 3.1"
          strokeWidth="1.5"
          strokeLinecap="round"
          className="fill-none stroke-st-backlog"
        />
      )}
    </svg>
  );
}
