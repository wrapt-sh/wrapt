import { cn } from '@wrapt/ui';
import { useId, type ReactNode } from 'react';

/*
 * The small parts of the loop dialog, named after the mockup's classes: `.field` and `.lbl`,
 * `.fchip`, `.opt`, `.seg`. Each is a real form control (radio, button with aria-pressed) so the
 * keyboard and the screen reader get what the mockup's buttons give the mouse.
 */

/** `.field`: a label above a control, and the message of the field's error under it. */
export function Field({
  label,
  htmlFor,
  error,
  errorId,
  children,
  className,
}: {
  label: string;
  htmlFor?: string;
  error?: string | undefined;
  errorId?: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div className={cn('flex flex-col gap-[5px]', className)}>
      {htmlFor === undefined ? (
        <span className="text-sm font-medium text-fg-2">{label}</span>
      ) : (
        <label htmlFor={htmlFor} className="text-sm font-medium text-fg-2">
          {label}
        </label>
      )}
      {children}
      {error !== undefined && (
        <p id={errorId} className="text-sm text-bad-ink">
          {error}
        </p>
      )}
    </div>
  );
}

/** A group's own label (`.lbl`) for a set of controls that have no single input. */
export function GroupField({
  label,
  error,
  children,
  className,
}: {
  label: string;
  error?: string | undefined;
  children: ReactNode;
  className?: string;
}) {
  const id = useId();
  return (
    <div role="group" aria-labelledby={id} className={cn('flex flex-col gap-[5px]', className)}>
      <span id={id} className="text-sm font-medium text-fg-2">
        {label}
      </span>
      {children}
      {error !== undefined && <p className="text-sm text-bad-ink">{error}</p>}
    </div>
  );
}

/** `.fchip`: a pill button; `pressed` is the mockup's `.on`. */
export function Chip({
  pressed,
  disabled,
  title,
  onClick,
  children,
}: {
  pressed: boolean;
  disabled?: boolean;
  title?: string | undefined;
  onClick: () => void;
  children: ReactNode;
}) {
  return (
    <button
      type="button"
      aria-pressed={pressed}
      disabled={disabled}
      title={title}
      onClick={onClick}
      className="inline-flex h-6 items-center gap-1.5 rounded-sm border border-line-2 px-[9px] text-sm font-medium text-fg-2 outline-none hover:border-fg-3 hover:text-fg focus-visible:[box-shadow:var(--ring-focus)] aria-pressed:border-[color-mix(in_oklab,var(--accent)_35%,transparent)] aria-pressed:bg-accent-soft aria-pressed:text-accent-ink disabled:cursor-default disabled:opacity-50 disabled:hover:border-line-2 disabled:hover:text-fg-2"
    >
      {children}
    </button>
  );
}

/** `.opt`: a card that is one choice of a radio group. */
export function OptionCard({
  name,
  checked,
  disabled,
  title,
  description,
  onSelect,
}: {
  name: string;
  checked: boolean;
  disabled?: boolean;
  title: string;
  description: string;
  onSelect: () => void;
}) {
  return (
    <label className="flex cursor-default flex-col gap-[3px] rounded-lg border border-line-2 px-3 py-2.5 text-left hover:border-fg-3 has-checked:border-accent has-checked:bg-accent-soft has-checked:shadow-[0_0_0_1px_var(--accent)] has-focus-visible:[box-shadow:var(--ring-focus)] has-disabled:opacity-60 has-disabled:hover:border-line-2">
      <input
        type="radio"
        name={name}
        checked={checked}
        disabled={disabled}
        onChange={onSelect}
        className="sr-only"
      />
      <b className="text-md font-semibold">{title}</b>
      <span className="text-sm text-fg-2">{description}</span>
    </label>
  );
}

/** `.seg`: a segmented control of radios. */
export function Segmented<T extends string>({
  label,
  value,
  options,
  onChange,
}: {
  label: string;
  value: T;
  options: readonly { value: T; label: string }[];
  onChange: (value: T) => void;
}) {
  const name = useId();
  return (
    <div
      role="radiogroup"
      aria-label={label}
      className="inline-flex self-start rounded-[7px] border border-line bg-sunken p-0.5"
    >
      {options.map((option) => (
        <label
          key={option.value}
          className="inline-flex h-[22px] cursor-default items-center rounded-[5px] px-2.5 text-sm font-medium text-fg-2 hover:text-fg has-checked:bg-surface has-checked:text-fg has-checked:shadow-[0_0_0_1px_var(--line),var(--shadow-sm)] has-focus-visible:[box-shadow:var(--ring-focus)]"
        >
          <input
            type="radio"
            name={name}
            value={option.value}
            checked={option.value === value}
            onChange={() => {
              onChange(option.value);
            }}
            className="sr-only"
          />
          {option.label}
        </label>
      ))}
    </div>
  );
}
