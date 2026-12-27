import { cva, type VariantProps } from 'class-variance-authority';
import type { ComponentProps } from 'react';
import { cn } from '../lib/cn';

const ring = cva(
  'block shrink-0 animate-spin rounded-full border-2 border-line-2 border-t-accent motion-reduce:animate-none',
  {
    variants: { size: { sm: 'size-3', md: 'size-4.5' } },
    defaultVariants: { size: 'sm' },
  },
);

export interface SpinnerProps
  extends Omit<ComponentProps<'span'>, 'children' | 'role'>, VariantProps<typeof ring> {
  /** Announced to screen readers; visually hidden. */
  label?: string;
}

/** A small rotating ring (the mockup's `.spin`). It stands still under reduced motion. */
export function Spinner({ size = 'sm', label = 'Loading', className, ...props }: SpinnerProps) {
  return (
    <span
      {...props}
      role="status"
      data-slot="spinner"
      data-size={size}
      className={cn('inline-flex shrink-0', className)}
    >
      <span aria-hidden="true" className={ring({ size })} />
      <span className="sr-only">{label}</span>
    </span>
  );
}
