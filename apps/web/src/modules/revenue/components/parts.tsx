import { cn } from '@wrapt/ui';
import type { ReactNode } from 'react';
import { MOVEMENT_TYPES, type MovementKind } from '../types';

const SWATCH: Record<MovementKind, string> = {
  new: 'bg-mv-new',
  expansion: 'bg-mv-exp',
  reactivation: 'bg-mv-react',
  contraction: 'bg-mv-contr',
  churn: 'bg-mv-churn',
};

/** Movement kind to its label (`expansion` to `Expansion`). */
export const MOVEMENT_LABEL: Record<string, string> = Object.fromEntries(
  MOVEMENT_TYPES.map((t) => [t.key, t.label]),
);

const TYPE = Object.fromEntries(MOVEMENT_TYPES.map((t) => [t.key, t])) as Record<
  MovementKind,
  (typeof MOVEMENT_TYPES)[number]
>;

/** The mockup's `.typ`: a coloured square and the movement's name. Unknown kinds print as sent. */
export function MovementType({ kind }: { kind: string }) {
  const known = kind in TYPE ? TYPE[kind as MovementKind] : undefined;
  return (
    <span className="inline-flex items-center gap-1.5 text-xs whitespace-nowrap text-fg-2">
      <i
        aria-hidden="true"
        className={cn('size-2 flex-none rounded-[2px] bg-fg-3', known && SWATCH[known.key])}
      />
      {known?.label ?? kind}
    </span>
  );
}

/** The mockup's `.legend` over a chart: the five movement types and the net line. */
export function MovementLegend() {
  return (
    <div className="mb-2 flex flex-wrap gap-3 text-xs text-fg-2">
      {MOVEMENT_TYPES.map((t) => (
        <span key={t.key} className="inline-flex items-center gap-1.5">
          <i aria-hidden="true" className={cn('size-2 rounded-[2px]', SWATCH[t.key])} />
          {t.label}
        </span>
      ))}
      <span className="inline-flex items-center gap-1.5">
        <i aria-hidden="true" className="h-0.5 w-3 rounded-[1px] bg-fg" />
        Net
      </span>
    </div>
  );
}

/** `.good` / `.bad` for a signed amount. */
export const deltaTone = (cents: number): string => (cents < 0 ? 'text-bad-ink' : 'text-good-ink');

/** A faint one-line note (`.faint`, 12 px). */
export function Faint({ children, className }: { children: ReactNode; className?: string }) {
  return <div className={cn('text-xs text-fg-3', className)}>{children}</div>;
}

/** An error line for a failed read; `what` names the thing that did not load. */
export function LoadError({ what }: { what: string }) {
  return (
    <p role="alert" className="text-bad-ink">
      {`${what} could not be loaded.`}
    </p>
  );
}

export function Loading() {
  return (
    <p role="status" className="text-fg-3">
      Loading
    </p>
  );
}

/** The mockup's `.legend` with square swatches (cash and metered charts). */
export function SwatchLegend({ items }: { items: readonly { label: string; color: string }[] }) {
  return (
    <div className="flex flex-wrap gap-3 text-xs text-fg-2">
      {items.map((item) => (
        <span key={item.label} className="inline-flex items-center gap-1.5">
          <i
            aria-hidden="true"
            className="size-2 rounded-[2px]"
            style={{ background: item.color }}
          />
          {item.label}
        </span>
      ))}
    </div>
  );
}
