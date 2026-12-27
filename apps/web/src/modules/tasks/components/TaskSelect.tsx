import {
  Select,
  SelectContent,
  SelectGroup,
  SelectGroupLabel,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@wrapt/ui';

/**
 * A control of the task rail (mockup `.tv-v`, `.tv-in`): the value reads as text in line with the
 * other values; the ground shows on hover and the box on focus or an error.
 */
export const QUIET_FIELD =
  '-ml-1.5 w-[calc(100%+6px)] rounded-md border-transparent bg-transparent px-[5px] text-md hover:border-transparent hover:bg-hover focus:bg-surface';

export interface SelectOption {
  value: string;
  label: string;
  group?: string;
}
export function TaskSelect({
  label,
  value,
  options,
  onChange,
  id,
  error,
  disabled,
  appearance,
  fullWidth,
}: {
  label: string;
  value: string;
  options: readonly SelectOption[];
  onChange: (value: string) => void;
  id?: string | undefined;
  error?: string | undefined;
  disabled?: boolean | undefined;
  /** `ghost`: a quiet chip. `rail`: text in the task rail, with no box until it is pointed at. */
  appearance?: 'ghost' | 'rail' | undefined;
  /** Stretch the trigger to its container (the New task window's right column). */
  fullWidth?: boolean | undefined;
}) {
  const groups = [...new Set(options.map((o) => o.group ?? ''))];
  return (
    <Select
      disabled={disabled}
      items={[...options]}
      value={value}
      onValueChange={(next) => {
        if (next !== null) onChange(next);
      }}
    >
      <SelectTrigger
        className={
          appearance === 'rail'
            ? `${QUIET_FIELD} flex h-7 max-md:h-10 [&>:last-child]:opacity-0 hover:[&>:last-child]:opacity-100 ${value === '' ? 'text-fg-3' : ''}`
            : appearance === 'ghost'
              ? 'h-control-sm border-transparent bg-transparent px-2 text-sm text-fg-2 hover:border-transparent hover:bg-hover hover:text-fg focus:border-accent'
              : fullWidth
                ? 'w-full'
                : undefined
        }
        id={id}
        aria-label={label}
        aria-invalid={Boolean(error)}
        aria-describedby={error && id ? `${id}-error` : undefined}
      >
        <SelectValue />
      </SelectTrigger>
      <SelectContent>
        {groups.map((group) => (
          <SelectGroup key={group}>
            {group && <SelectGroupLabel>{group}</SelectGroupLabel>}
            {options
              .filter((o) => (o.group ?? '') === group)
              .map((o) => (
                <SelectItem key={o.value} value={o.value}>
                  {o.label}
                </SelectItem>
              ))}
          </SelectGroup>
        ))}
      </SelectContent>
    </Select>
  );
}
