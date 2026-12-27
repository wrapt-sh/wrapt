import type { ComponentProps } from 'react';
import { cn } from '../lib/cn';

export const PRIORITY_VALUES = ['urgent', 'high', 'medium', 'low', 'none'] as const;
export type Priority = (typeof PRIORITY_VALUES)[number];

/** How many of the three signal bars are lit. */
const LIT: Record<'high' | 'medium' | 'low', number> = { high: 3, medium: 2, low: 1 };
/** Bars: x, y, height (viewBox units). */
const BARS = [
  [1.5, 8.5, 4],
  [5.7, 5.5, 7],
  [9.9, 2.5, 10],
] as const;
const DOTS = [1.5, 6, 10.5] as const;

export interface PriorityGlyphProps extends Omit<ComponentProps<'svg'>, 'children'> {
  priority: Priority;
  /** The accessible name, for example "High". Required. */
  label: string;
  size?: number;
}

/** Linear-style priority (mockup `priIcon`): urgent badge, three signal bars, or dots for none. */
export function PriorityGlyph({
  priority,
  label,
  size = 14,
  className,
  ...props
}: PriorityGlyphProps) {
  return (
    <svg
      data-slot="priority-glyph"
      role="img"
      aria-label={label}
      width={size}
      height={size}
      viewBox="0 0 14 14"
      className={cn('shrink-0', className)}
      {...props}
    >
      <title>{label}</title>
      {priority === 'urgent' && (
        <>
          <rect x="1" y="1" width="12" height="12" rx="3" className="fill-pri-urgent" />
          <path
            d="M7 3.8v3.8"
            strokeWidth="1.6"
            strokeLinecap="round"
            className="stroke-on-glyph"
          />
          <circle cx="7" cy="10" r="0.95" className="fill-on-glyph" />
        </>
      )}
      {priority === 'none' &&
        DOTS.map((x) => (
          <rect key={x} x={x} y="6.25" width="2" height="1.5" rx="0.5" className="fill-fg-3" />
        ))}
      {priority !== 'urgent' &&
        priority !== 'none' &&
        BARS.map(([x, y, h], i) => (
          <rect
            key={x}
            x={x}
            y={y}
            width="2.6"
            height={h}
            rx="0.8"
            className={i < LIT[priority] ? 'fill-fg-2' : 'fill-line-2'}
          />
        ))}
    </svg>
  );
}
