import { toApiError } from '@wrapt/api-client/query';
import { Checkbox } from '@wrapt/ui';
import { useId, type ReactNode } from 'react';

/*
 * The small form parts the A/B modals and inline editors share. They follow the mockup's
 * `field` (a label above the control, `.bad` for an error) and the repo's native-select style.
 */

export const SELECT_CLASS =
  'h-control w-full min-w-0 rounded-sm border border-line-control bg-surface px-2 text-md text-fg disabled:opacity-50';

export const GRID2 = 'grid grid-cols-2 gap-3 max-[640px]:grid-cols-1';

/** A label above its control; the control gets the label through `htmlFor`. */
export function Field({
  label,
  hint,
  children,
}: {
  label: string;
  hint?: string | undefined;
  /** Receives the id to put on the control. */
  children: (id: string) => ReactNode;
}) {
  const id = useId();
  return (
    <div className="flex min-w-0 flex-col gap-1">
      <label htmlFor={id} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      {children(id)}
      {hint ? <span className="text-xs text-fg-3">{hint}</span> : null}
    </div>
  );
}

/** The error text of a failed write: the first field message the server gave, else its detail. */
export function errorText(
  error: unknown,
  fallback = 'That did not work. Try again.',
  noun = 'test',
): string {
  const e = toApiError(error);
  const field = e.problem?.errors?.find((x) => x.message)?.message;
  if (field) return field;
  if (e.status === 403) return e.problem?.detail ?? `You cannot do that on this ${noun}.`;
  if (e.status === 412 || e.kind === 'version_conflict')
    return `The ${noun} changed since you opened it. It is updated: check it and try again.`;
  return e.problem?.detail ?? (e.message !== '' ? e.message : fallback);
}

/** A write's error line (mockup `.bad`). */
export function ErrorLine({ message }: { message: string | undefined }) {
  return message ? (
    <p role="alert" className="text-[12.5px] text-bad-ink">
      {message}
    </p>
  ) : null;
}

/** A whole number from a text field; `undefined` when empty or not one. */
export function wholeNumber(text: string): number | undefined {
  const t = text.trim();
  return /^\d+$/.test(t) ? Number(t) : undefined;
}

/** A decimal number from a text field; `undefined` when empty or not one. */
export function decimal(text: string): number | undefined {
  const t = text.trim();
  if (t === '') return undefined;
  const n = Number(t);
  return Number.isFinite(n) ? n : undefined;
}

/** A checkbox with its text: the box is named by `aria-label`, the visible text clicks it too. */
export function CheckRow({
  label,
  checked,
  disabled = false,
  onChange,
}: {
  label: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
}) {
  return (
    <div className="flex items-center gap-2 text-md">
      <Checkbox
        aria-label={label}
        checked={checked}
        disabled={disabled}
        onCheckedChange={(on) => {
          onChange(on);
        }}
      />
      <span
        aria-hidden="true"
        className="min-w-0 cursor-default"
        onClick={() => {
          if (!disabled) onChange(!checked);
        }}
      >
        {label}
      </span>
    </div>
  );
}
