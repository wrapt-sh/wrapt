import { Check } from 'lucide-react';
import { Icon } from '../glyphs/icon';
import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent,
  type ReactNode,
} from 'react';
import { cn } from '../lib/cn';

export interface PickerOption {
  /** The value passed to `onPick`; unique within the list. */
  value: string;
  label: string;
  /** A leading glyph, for example a status icon or a colour dot. */
  icon?: ReactNode | undefined;
  /** The muted mono hint on the right: a number or a shortcut. */
  hint?: string | undefined;
  /** Extra text the filter matches, besides the label. */
  keywords?: string | undefined;
  disabled?: boolean | undefined;
}

export interface PickerListProps {
  /** The accessible name and placeholder of the filter field, for example "Change priority to…". */
  label: string;
  options: readonly PickerOption[];
  /** The values that show a check and `aria-selected`. */
  selected: readonly string[];
  onPick: (value: string) => void;
  /** A multi-select list: it stays open after a pick (the caller decides) and says so to AT. */
  multi?: boolean | undefined;
  /** A digit key picks the option whose `hint` equals it while the filter is empty. */
  numbered?: boolean | undefined;
  focusOnOpen?: boolean | undefined;
  /** ArrowLeft while the filter is empty (leave a submenu). */
  onBack?: (() => void) | undefined;
  /** Escape; when given the key is stopped, otherwise it bubbles to the enclosing popup. */
  onEscape?: (() => void) | undefined;
  emptyText?: string | undefined;
  footer?: ReactNode | undefined;
  /** A controlled filter text; the list keeps its own when omitted. */
  query?: string | undefined;
  onQueryChange?: ((query: string) => void) | undefined;
}

const matches = (option: PickerOption, query: string) => {
  const needle = query.trim().toLowerCase();
  return needle === '' || `${option.label} ${option.keywords ?? ''}`.toLowerCase().includes(needle);
};

/**
 * A filter field over a listbox, the one list behind every property picker. Keys it handles are
 * stopped so an enclosing Base UI Menu keeps its typeahead and arrow navigation out of the way.
 */
export function PickerList({
  label,
  options,
  selected,
  onPick,
  multi = false,
  numbered = false,
  focusOnOpen = false,
  onBack,
  onEscape,
  emptyText = 'No matches',
  footer,
  query: controlledQuery,
  onQueryChange,
}: PickerListProps) {
  const id = useId();
  const input = useRef<HTMLInputElement>(null);
  const [innerQuery, setInnerQuery] = useState('');
  const query = controlledQuery ?? innerQuery;
  const [activeValue, setActiveValue] = useState<string | null>(null);
  const visible = useMemo(() => options.filter((o) => matches(o, query)), [options, query]);
  const enabled = visible.filter((o) => !o.disabled);
  const active =
    enabled.find((o) => o.value === activeValue) ??
    (query.trim() === '' ? enabled.find((o) => selected.includes(o.value)) : undefined) ??
    enabled[0];
  const optionId = (value: string) =>
    `${id}-opt-${String(options.findIndex((o) => o.value === value))}`;

  useEffect(() => {
    if (focusOnOpen) input.current?.focus();
  }, [focusOnOpen]);
  useEffect(() => {
    if (!active) return;
    const el = document.getElementById(optionId(active.value));
    if (el && typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'nearest' });
    // eslint-disable-next-line react-hooks/exhaustive-deps -- optionId is derived from options
  }, [active?.value]);

  const setQuery = (next: string) => {
    setInnerQuery(next);
    setActiveValue(null);
    onQueryChange?.(next);
  };
  const move = (to: 'next' | 'previous' | 'first' | 'last') => {
    if (enabled.length === 0) return;
    const index = active ? enabled.indexOf(active) : 0;
    const next =
      to === 'first'
        ? 0
        : to === 'last'
          ? enabled.length - 1
          : (index + (to === 'next' ? 1 : -1) + enabled.length) % enabled.length;
    setActiveValue(enabled[next]?.value ?? null);
  };
  const onKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    const { key } = event;
    const printable = key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey;
    if (event.ctrlKey || event.metaKey || event.altKey) {
      // A chord in the filter is text editing (⌘⌫ deletes a line), not a task shortcut.
      event.stopPropagation();
      return;
    }
    if (key === 'Escape') {
      if (onEscape) {
        event.stopPropagation();
        onEscape();
      }
      return;
    }
    if (key === 'ArrowDown' || key === 'ArrowUp' || key === 'Home' || key === 'End') {
      event.preventDefault();
      event.stopPropagation();
      move(
        key === 'ArrowDown'
          ? 'next'
          : key === 'ArrowUp'
            ? 'previous'
            : key === 'Home'
              ? 'first'
              : 'last',
      );
      return;
    }
    if (key === 'Enter') {
      event.preventDefault();
      event.stopPropagation();
      if (active) onPick(active.value);
      return;
    }
    if (key === 'ArrowLeft' || key === 'ArrowRight') {
      event.stopPropagation();
      if (key === 'ArrowLeft' && query === '' && onBack) {
        event.preventDefault();
        onBack();
      }
      return;
    }
    if (printable) {
      event.stopPropagation();
      if (numbered && query === '' && /^[0-9]$/.test(key)) {
        const hit = enabled.find((o) => o.hint === key);
        if (hit) {
          event.preventDefault();
          onPick(hit.value);
        }
      }
    }
  };

  return (
    <div className="flex min-w-0 flex-col">
      <input
        ref={input}
        role="combobox"
        aria-expanded="true"
        aria-autocomplete="list"
        aria-label={label}
        aria-controls={`${id}-list`}
        aria-activedescendant={active ? optionId(active.value) : undefined}
        placeholder={label}
        autoComplete="off"
        spellCheck={false}
        value={query}
        onChange={(event) => {
          setQuery(event.target.value);
        }}
        onKeyDown={onKeyDown}
        className="h-control w-full border-0 border-b border-line bg-transparent px-2 text-md text-fg outline-none placeholder:text-fg-3"
      />
      <ul
        id={`${id}-list`}
        role="listbox"
        aria-label={label}
        aria-multiselectable={multi ? true : undefined}
        className="m-0 max-h-72 list-none overflow-y-auto p-1"
        onMouseDown={(event) => {
          event.preventDefault();
        }}
      >
        {visible.map((option) => {
          const isSelected = selected.includes(option.value);
          const isActive = active?.value === option.value;
          return (
            // eslint-disable-next-line jsx-a11y/click-events-have-key-events -- the filter combobox owns the keyboard
            <li
              key={option.value}
              id={optionId(option.value)}
              role="option"
              aria-selected={isSelected}
              aria-disabled={option.disabled ? true : undefined}
              aria-keyshortcuts={option.hint?.length === 1 ? option.hint : undefined}
              data-active={isActive ? '' : undefined}
              className={cn(
                'flex h-7.5 cursor-default items-center gap-2 rounded-sm px-2 text-md text-fg select-none',
                isActive && 'bg-hover',
                option.disabled && 'opacity-50',
              )}
              onMouseMove={() => {
                if (!option.disabled && !isActive) setActiveValue(option.value);
              }}
              onClick={() => {
                if (!option.disabled) onPick(option.value);
              }}
            >
              {option.icon !== undefined && (
                <span
                  aria-hidden="true"
                  className="flex size-4 shrink-0 items-center justify-center text-fg-3"
                >
                  {option.icon}
                </span>
              )}
              <span className="min-w-0 flex-1 truncate">{option.label}</span>
              {isSelected && <Icon icon={Check} size={14} className="shrink-0 text-fg-2" />}
              {option.hint !== undefined && (
                <span aria-hidden="true" className="shrink-0 font-mono text-sm text-fg-3">
                  {option.hint}
                </span>
              )}
            </li>
          );
        })}
      </ul>
      {visible.length === 0 && (
        <p role="status" className="px-3 py-2 text-md text-fg-3">
          {emptyText}
        </p>
      )}
      {footer}
    </div>
  );
}
