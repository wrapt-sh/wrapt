import { Button, cn, Input } from '@wrapt/ui';
import type { ComponentProps } from 'react';
import { CURRENCY_UNKNOWN_HINT } from '../hooks/useCompanyCurrency';

/**
 * An amount input with the company currency as a fixed unit inside its right edge (the mockup's
 * `.cp-unit`): there is no currency select, because every amount is in the one company currency
 * (CMP-FR-48). While the currency is unknown the unit reads "…" and the form's submit is off.
 */
export function UnitInput({
  unit,
  invalid,
  className,
  ...props
}: ComponentProps<typeof Input> & { unit: string | undefined; invalid?: boolean }) {
  return (
    <div className="relative flex items-center">
      <Input
        {...props}
        aria-invalid={invalid ? true : undefined}
        className={cn('pr-12', className)}
      />
      <span
        className="pointer-events-none absolute right-2.5 text-xs text-fg-3"
        title="Company currency, set in Admin"
      >
        {unit ?? '…'}
      </span>
    </div>
  );
}

/** Shown under a money field while the company currency is unknown: why submit is off, and retry. */
export function CurrencyHint({ retry }: { retry: () => void }) {
  return (
    <p role="status" className="flex flex-wrap items-center gap-2 text-[12.5px] text-fg-3">
      {CURRENCY_UNKNOWN_HINT}
      <Button type="button" size="sm" variant="ghost" onClick={retry}>
        Try again
      </Button>
    </p>
  );
}
