import { Combobox, type ComboboxOption } from '@wrapt/ui';
import { useId } from 'react';
import type { LabelRef } from '../types';

export interface TagComboboxProps {
  catalog: readonly LabelRef[];
  /** The selected tag names. */
  value: readonly string[];
  onChange: (names: string[]) => void;
  /** Members may create tags; when false, only catalog tags can be picked. */
  canCreate: boolean;
  /** The visible label text; also names the input. Default "Tags". */
  label?: string | undefined;
  id?: string | undefined;
  /** An error message; shown under the field and marks it invalid. */
  error?: string | undefined;
  placeholder?: string | undefined;
}

/** Tags as chips with a search dropdown and, for members, "Create tag". */
export function TagCombobox({
  catalog,
  value,
  onChange,
  canCreate,
  label = 'Tags',
  id,
  error,
  placeholder = 'Add tags…',
}: TagComboboxProps) {
  const generated = useId();
  const inputId = id ?? generated;
  const errorId = `${inputId}-error`;
  const options: ComboboxOption[] = catalog.map((tag) => ({
    value: tag.name,
    label: tag.name,
    color: tag.color,
  }));
  return (
    <div className="flex min-w-0 flex-col gap-1.25">
      <label htmlFor={inputId} className="text-sm font-medium text-fg-2">
        {label}
      </label>
      <Combobox
        id={inputId}
        aria-label={label}
        options={options}
        value={value}
        placeholder={placeholder}
        invalid={error !== undefined}
        onValueChange={onChange}
        {...(canCreate
          ? {
              onCreate: (name: string) => {
                const exists = value.some((v) => v.toLowerCase() === name.toLowerCase());
                onChange(exists ? [...value] : [...value, name]);
              },
              createLabel: (name: string) => `Create tag "${name}"`,
            }
          : {})}
      />
      {error === undefined ? null : (
        <p id={errorId} role="alert" className="text-sm text-bad-ink">
          {error}
        </p>
      )}
    </div>
  );
}
