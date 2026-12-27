// Source: shadcn/ui badge (a styled span; Base UI has no badge part).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.pill` and its final override).
import { cva, type VariantProps } from 'class-variance-authority';
import type { ComponentProps } from 'react';
import { cn } from '../lib/cn';

export const PILL_VARIANTS = [
  'neutral',
  'run',
  'idle',
  'done',
  'ship',
  'keep',
  'draft',
  'rec',
  'sched',
  'accent',
] as const;
export type PillVariant = (typeof PILL_VARIANTS)[number];

const pillVariants = cva(
  'inline-flex h-5 items-center gap-1.25 rounded-sm bg-sunken px-2 text-xs font-medium whitespace-nowrap text-fg-2 shadow-[inset_0_0_0_1px_var(--line)]',
  {
    variants: {
      variant: {
        neutral: '',
        run: 'text-fg',
        idle: '',
        done: '',
        ship: 'text-good-ink',
        keep: '',
        draft: 'bg-transparent shadow-[inset_0_0_0_1px_var(--line-2)]',
        rec: 'text-bad-ink',
        sched: '',
        accent: 'bg-hover text-fg shadow-none',
      },
    },
    defaultVariants: { variant: 'neutral' },
  },
);

/** The dot colour per variant; variants without an entry have no dot. */
const DOT: Partial<Record<PillVariant, string>> = {
  run: 'bg-good',
  idle: 'bg-warn',
  done: 'bg-fg-3',
  ship: 'bg-good',
  keep: 'bg-fg-3',
  rec: 'animate-pulse bg-bad',
  sched: 'bg-s1',
};

export interface PillProps
  extends Omit<ComponentProps<'span'>, 'children'>, VariantProps<typeof pillVariants> {
  /** The status text. Required: colour is never the only carrier of the meaning. */
  children: React.ReactNode;
}

/** A small status label with an optional coloured dot. */
export function Pill({ className, variant = 'neutral', children, ...props }: PillProps) {
  const dot = DOT[variant ?? 'neutral'];
  return (
    <span
      data-slot="pill"
      data-variant={variant}
      className={cn(pillVariants({ variant }), className)}
      {...props}
    >
      {dot ? (
        <span
          aria-hidden="true"
          data-slot="pill-dot"
          className={cn('size-1.5 rounded-full', dot)}
        />
      ) : null}
      {children}
    </span>
  );
}
