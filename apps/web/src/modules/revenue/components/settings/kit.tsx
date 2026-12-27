import { cn, Input } from '@wrapt/ui';
import { toApiError, type ApiError } from '@wrapt/api-client/query';
import type { ReactNode } from 'react';
import { useCurrentUser } from '@/shell/sdk';

/** A labelled form field (the Segments form's `FIELD`). */
export const FIELD = 'flex min-w-0 flex-col gap-1 text-sm font-medium';
export const SELECT =
  'h-control w-full rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-60';

/** Whether the viewer changes revenue settings (the server's `revenue:admin`, mirrored by role). */
export function useRevenueAdmin(): boolean {
  return useCurrentUser().role === 'admin';
}

/** The refusal of a change, in words (a 403 is shown, never hidden). */
export const FORBIDDEN = 'You may not change revenue settings.';

/** Whether the error is the server's refusal. */
export const isForbidden = (error: unknown): boolean => toApiError(error).status === 403;

/**
 * An error as a sentence: the refusal, the write guard's own words, the page's own reading of the
 * problem (`known`), else `fallback`.
 */
export function describeError(
  error: unknown,
  fallback: string,
  known?: (error: ApiError) => string | undefined,
): string {
  const e = toApiError(error);
  if (e.status === 403) return FORBIDDEN;
  if (e.kind === 'offline' || e.kind === 'maintenance') return e.message;
  return known?.(e) ?? fallback;
}

/** The problem's `reason` member (`overlapping_override`, `already_exists`). */
export const reasonOf = (error: ApiError): string | undefined => error.problem?.reason;

/** Why the controls are disabled, for people who may read but not write. */
export function ReadOnlyNote({ children }: { children: ReactNode }) {
  return <p className="mb-2 text-xs text-fg-3">{children}</p>;
}

/** The result of the last action, polite and named for assistive technology. */
export function Result({ children }: { children: ReactNode }) {
  return (
    <p role="status" aria-label="Result" className="mb-3 text-good-ink">
      {children}
    </p>
  );
}

/** An inline error under a form or above a table. */
export function InlineError({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <p role="alert" className={cn('text-bad-ink', className)}>
      {children}
    </p>
  );
}

/** A text field of a form: the label is its accessible name. */
export function Text({
  label,
  value,
  onChange,
  disabled,
  type = 'text',
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  disabled: boolean;
  type?: 'text' | 'number' | 'date';
}) {
  return (
    <label className={FIELD}>
      {label}
      <Input
        type={type}
        disabled={disabled}
        value={value}
        {...(type === 'number' ? { min: 0, step: 'any' } : {})}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      />
    </label>
  );
}
