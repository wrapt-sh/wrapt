// Source: Base UI Combobox (multiple), styled like the Select and the mockup's tag box.
import { Combobox as BaseCombobox } from '@base-ui/react/combobox';
import { Check, ChevronDown, Plus, X } from 'lucide-react';
import { useRef, useState } from 'react';
import { Icon } from '../glyphs/icon';
import { cn } from '../lib/cn';

export interface ComboboxOption {
  /** The stable value stored in `value`. */
  value: string;
  /** What the chip and the list show. */
  label: string;
  /** A CSS colour for the swatch before the label. */
  color?: string | undefined;
}

export interface ComboboxProps {
  options: readonly ComboboxOption[];
  /** The selected values. A value without an option still shows as a chip (its own text). */
  value: readonly string[];
  onValueChange: (value: string[]) => void;
  /** When set, a name that matches no option (case-insensitively) offers a create item; picking it calls this. */
  onCreate?: ((name: string) => void) | undefined;
  /** The text of the create item. Default: `Create "name"`. */
  createLabel?: ((name: string) => string) | undefined;
  placeholder?: string | undefined;
  /** The text when nothing matches and creating is not offered. */
  emptyText?: string | undefined;
  /** The accessible name of the search input (or use `id` with an external label). */
  'aria-label'?: string | undefined;
  id?: string | undefined;
  invalid?: boolean | undefined;
  disabled?: boolean | undefined;
  className?: string | undefined;
}

/** Prefix of the synthetic "create" item's value; no real option starts with a NUL. */
const CREATE = '\u0000create:';

/**
 * A multiple-select combobox: chips with remove buttons, a search input, a chevron and a list of
 * options (selected ones are marked). Filtering is done here (case-insensitive substring), so the
 * create item can be offered next to the matches.
 */
export function Combobox({
  options,
  value,
  onValueChange,
  onCreate,
  createLabel = (name) => `Create "${name}"`,
  placeholder,
  emptyText = 'No matches',
  id,
  invalid,
  disabled,
  className,
  'aria-label': ariaLabel,
}: ComboboxProps) {
  const anchor = useRef<HTMLDivElement | null>(null);
  const [query, setQuery] = useState('');
  const text = query.trim();
  const needle = text.toLowerCase();
  const labelOf = (v: string) => options.find((o) => o.value === v)?.label ?? v;
  const colorOf = (v: string) => options.find((o) => o.value === v)?.color;

  const matches = options.filter((o) => o.label.toLowerCase().includes(needle)).map((o) => o.value);
  const known =
    options.some((o) => o.label.toLowerCase() === needle) ||
    value.some((v) => v.toLowerCase() === needle);
  const offerCreate = onCreate !== undefined && text !== '' && !known;
  const items = offerCreate ? [...matches, CREATE + text] : matches;

  return (
    <BaseCombobox.Root
      multiple
      autoHighlight
      filter={null}
      items={items}
      value={[...value]}
      inputValue={query}
      disabled={disabled === true}
      itemToStringLabel={(item: string) =>
        item.startsWith(CREATE) ? item.slice(CREATE.length) : labelOf(item)
      }
      onInputValueChange={(next, details) => {
        const reason: string = details.reason;
        if (reason === 'item-press') return;
        setQuery(next);
      }}
      onValueChange={(next: string[]) => {
        const created = next.find((v) => v.startsWith(CREATE));
        setQuery('');
        if (created !== undefined) {
          onCreate?.(created.slice(CREATE.length));
          return;
        }
        onValueChange(next);
      }}
    >
      <BaseCombobox.Chips
        ref={anchor}
        data-slot="combobox-chips"
        aria-invalid={invalid === true ? true : undefined}
        className={cn(
          'relative flex min-h-control min-w-0 flex-wrap items-center gap-1 rounded-sm border border-line-control bg-surface py-0.75 pr-8 pl-1 text-md text-fg hover:border-fg-3 focus-within:border-accent focus-within:[box-shadow:var(--ring-focus)] aria-invalid:border-bad aria-invalid:focus-within:border-accent',
          disabled === true && 'opacity-50',
          className,
        )}
      >
        {value.map((v) => (
          <BaseCombobox.Chip
            key={v}
            data-slot="combobox-chip"
            className="inline-flex h-5.5 max-w-full items-center gap-1.5 rounded-sm bg-sunken pr-0.75 pl-1.75 text-sm text-fg-2 ring-1 ring-line ring-inset data-highlighted:bg-accent-soft data-highlighted:text-accent-ink"
          >
            <Swatch color={colorOf(v)} />
            <span className="truncate">{labelOf(v)}</span>
            <BaseCombobox.ChipRemove
              aria-label={`Remove ${labelOf(v)}`}
              className="inline-flex size-4 items-center justify-center rounded-xs text-fg-3 hover:bg-hover hover:text-fg"
            >
              <Icon icon={X} size={12} />
            </BaseCombobox.ChipRemove>
          </BaseCombobox.Chip>
        ))}
        <BaseCombobox.Input
          {...(id === undefined ? {} : { id })}
          {...(ariaLabel === undefined ? {} : { 'aria-label': ariaLabel })}
          {...(placeholder === undefined || value.length > 0 ? {} : { placeholder })}
          className="h-5.5 min-w-16 flex-1 bg-transparent px-1 text-md text-fg outline-none placeholder:text-fg-3"
        />
        <BaseCombobox.Trigger
          aria-label="Show options"
          className="absolute top-0 right-0 inline-flex h-control w-8 items-center justify-center text-fg-3 outline-none"
        >
          <Icon icon={ChevronDown} size={14} />
        </BaseCombobox.Trigger>
      </BaseCombobox.Chips>
      <BaseCombobox.Portal>
        <BaseCombobox.Positioner
          anchor={anchor}
          sideOffset={4}
          className="z-(--z-popover) outline-none"
        >
          <BaseCombobox.Popup
            data-slot="combobox-content"
            className="w-(--anchor-width) origin-(--transform-origin) rounded-md border border-line-2 bg-surface p-1 text-fg shadow-md outline-none transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0"
          >
            {items.length === 0 ? (
              <div className="px-2 py-1.5 text-md text-fg-3">{emptyText}</div>
            ) : null}
            <BaseCombobox.List className="max-h-60 overflow-y-auto">
              {(item: string) => {
                const create = item.startsWith(CREATE);
                return (
                  <BaseCombobox.Item
                    key={item}
                    value={item}
                    data-slot="combobox-item"
                    className="grid h-control cursor-default grid-cols-[1rem_1fr] items-center gap-2 rounded-sm px-2 text-md text-fg -outline-offset-2 select-none data-highlighted:bg-hover"
                  >
                    <BaseCombobox.ItemIndicator className="col-start-1 flex text-fg-2">
                      <Icon icon={Check} size={14} />
                    </BaseCombobox.ItemIndicator>
                    {create ? (
                      <span className="col-start-2 flex items-center gap-2 truncate text-accent-ink">
                        <Icon icon={Plus} size={14} />
                        {createLabel(item.slice(CREATE.length))}
                      </span>
                    ) : (
                      <span className="col-start-2 flex items-center gap-2 truncate">
                        <Swatch color={colorOf(item)} />
                        {labelOf(item)}
                      </span>
                    )}
                  </BaseCombobox.Item>
                );
              }}
            </BaseCombobox.List>
          </BaseCombobox.Popup>
        </BaseCombobox.Positioner>
      </BaseCombobox.Portal>
    </BaseCombobox.Root>
  );
}

function Swatch({ color }: { color: string | undefined }) {
  if (color === undefined || color === '') return null;
  return (
    <span
      aria-hidden="true"
      data-slot="combobox-swatch"
      className="size-2 shrink-0 rounded-full"
      style={{ backgroundColor: color }}
    />
  );
}
