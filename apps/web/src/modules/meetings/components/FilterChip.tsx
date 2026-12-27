import { cn } from '@wrapt/ui';

/** The classes of a chip (also the Filters button's): quiet, accent when on. */
export const chipClass = (active: boolean): string =>
  cn(
    'inline-flex h-6 items-center gap-1.5 rounded-md border px-2.25 text-sm font-medium outline-offset-2 focus-visible:outline-2 focus-visible:outline-accent',
    active
      ? 'border-accent/35 bg-accent-soft text-accent-ink'
      : 'border-line-2 text-fg-2 hover:border-fg-3 hover:text-fg',
  );

/** The mockup's `.fchip` (with its final override): a quiet toggle chip, accent when on. */
export function FilterChip({
  active,
  children,
  onClick,
}: {
  active: boolean;
  children: string;
  onClick: () => void;
}) {
  return (
    <button type="button" aria-pressed={active} onClick={onClick} className={chipClass(active)}>
      {children}
    </button>
  );
}
