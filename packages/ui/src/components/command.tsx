// Our own combobox (WAI-ARIA combobox with a listbox popup, `aria-activedescendant`) inside a
// Base UI Dialog. Base UI 1.9 `Autocomplete` has no controlled highlighted item, so it cannot keep
// the selection on the same item when results arrive (ADR-0026, UI0 spike, option c). Styled to the
// mockup (`.palette`, "Linear look" overrides); the shell comes from the shadcn/ui Dialog pattern.
import { Dialog as BaseDialog } from '@base-ui/react/dialog';
import { useVirtualizer } from '@tanstack/react-virtual';
import { Search } from 'lucide-react';
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useId,
  useMemo,
  useRef,
  useState,
} from 'react';
import { Icon } from '../glyphs/icon';
import { cn } from '../lib/cn';
import {
  buildLayout,
  groupLabelDomId,
  moveActive,
  optionDomId,
  resolveActive,
  type Layout,
  type Move,
} from './command-state';

// ---------------------------------------------------------------------------------------------
// Dialog
// ---------------------------------------------------------------------------------------------

export interface CommandDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** The dialog's accessible name, for example "Command palette". */
  label: string;
  children: React.ReactNode;
  /** Where to portal to; default is `document.body`. Stories use it to lay out a narrow screen. */
  container?: HTMLElement | null | undefined;
}

/**
 * The palette shell: a Base UI Dialog with the same backdrop as `DialogContent`, top-aligned
 * (12vh from the top), 640 px wide at most, `--r-lg`, `shadow-md`, from 600 px up; full screen
 * below 600 px. Focus is trapped; Esc closes; focus returns to where it was. Put a `Command`
 * inside; its input takes the initial focus because it is the first tabbable element.
 */
export function CommandDialog({
  open,
  onOpenChange,
  label,
  children,
  container,
}: CommandDialogProps) {
  return (
    <BaseDialog.Root open={open} onOpenChange={onOpenChange}>
      <BaseDialog.Portal {...(container ? { container } : {})}>
        <BaseDialog.Backdrop
          data-slot="dialog-backdrop"
          className="fixed inset-0 z-(--z-overlay) bg-scrim transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0"
        />
        <BaseDialog.Viewport
          data-slot="command-viewport"
          className="@container fixed inset-0 z-(--z-dialog) flex items-stretch justify-center"
        >
          <BaseDialog.Popup
            data-slot="command-dialog"
            aria-label={label}
            className="relative flex h-full w-full flex-col overflow-hidden bg-surface pt-[env(safe-area-inset-top,0px)] pr-[env(safe-area-inset-right,0px)] pb-[env(safe-area-inset-bottom,0px)] pl-[env(safe-area-inset-left,0px)] text-fg outline-none transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0 @min-[600px]:mt-[12vh] @min-[600px]:h-auto @min-[600px]:max-h-[70vh] @min-[600px]:w-[min(640px,calc(100%-32px))] @min-[600px]:self-start @min-[600px]:rounded-lg @min-[600px]:border @min-[600px]:border-line-2 @min-[600px]:p-0 @min-[600px]:shadow-md"
          >
            {children}
          </BaseDialog.Popup>
        </BaseDialog.Viewport>
      </BaseDialog.Portal>
    </BaseDialog.Root>
  );
}

// ---------------------------------------------------------------------------------------------
// Root
// ---------------------------------------------------------------------------------------------

export interface CommandItemData {
  /** Unique among all items; any string. The active item and `onSelect` are identified by it. */
  id: string;
}

export interface CommandGroupData<T extends CommandItemData = CommandItemData> {
  /** Unique among the groups; any string. */
  id: string;
  /** The visible label, also the group's accessible name. */
  label: string;
  items: readonly T[];
}

export interface CommandProps<T extends CommandItemData> {
  /** Already ranked and grouped by the caller; Command never filters or reorders them. Empty groups are skipped. */
  groups: readonly CommandGroupData<T>[];
  /** The query (controlled) ... */
  value?: string;
  /** ... or its initial value (uncontrolled). */
  defaultValue?: string;
  onValueChange?: (value: string) => void;
  /** The active item's id (controlled); `null` for none. Set it to put the selection on a given item. */
  activeId?: string | null;
  /** The initial active id (uncontrolled); counts as a choice by the user. */
  defaultActiveId?: string | null;
  /** The user moved the selection, or it fell back to another item because the old one is gone. */
  onActiveIdChange?: (id: string | null) => void;
  /** Keep option selection separate from the keyboard-active row (a multiple picker). */
  multiselectable?: boolean;
  /** Selected item ids when `multiselectable` is set; absent means no selections. */
  selectedIds?: ReadonlySet<string>;
  /** Enter on the active item, or a click on an item. */
  onSelect: (id: string, item: T) => void;
  /** The content of one option (the row element is the `CommandItem`). */
  renderItem: (item: T, state: { active: boolean }) => React.ReactNode;
  children: React.ReactNode;
  className?: string;
}

interface CommandContextValue {
  layout: Layout<CommandItemData>;
  listboxId: string;
  query: string;
  setQuery: (value: string) => void;
  /** The active id after the selection rule; what the DOM shows. */
  activeId: string | null;
  multiselectable: boolean;
  selectedIds: ReadonlySet<string> | undefined;
  move: (move: Move) => void;
  activate: (id: string, source: 'key' | 'pointer') => void;
  select: (id: string | null) => void;
  renderItem: (item: CommandItemData, state: { active: boolean }) => React.ReactNode;
  /** How the active item last changed; the list does not scroll for a pointer. */
  source: React.RefObject<'key' | 'pointer'>;
  pointer: React.RefObject<{ x: number; y: number } | null>;
}

const CommandContext = createContext<CommandContextValue | null>(null);

function useCommand(): CommandContextValue {
  const context = useContext(CommandContext);
  if (!context) throw new Error('Command parts must be rendered inside <Command>');
  return context;
}

/**
 * Root of the palette: owns the query, the active item (by id) and the keyboard. The list shows
 * `groups` as given; the active item follows the ADR-0026 rule (see `resolveActive`): it stays on
 * the same item when results change, falls back to the first item when it is gone or when the
 * user has not moved since the query changed. Focus never leaves the input
 * (`aria-activedescendant`). Renders a column that fills the dialog.
 */
export function Command<T extends CommandItemData>({
  groups,
  value,
  defaultValue = '',
  onValueChange,
  activeId: activeIdProp,
  defaultActiveId,
  onActiveIdChange,
  multiselectable = false,
  selectedIds,
  onSelect,
  renderItem,
  children,
  className,
}: CommandProps<T>) {
  const listboxId = useId();
  const layout = useMemo(() => buildLayout(groups), [groups]);
  const byId = useMemo(() => {
    const map = new Map<string, T>();
    for (const group of layout.groups) for (const item of group.items) map.set(item.id, item);
    return map;
  }, [layout]);

  const [queryState, setQueryState] = useState(defaultValue);
  const query = value ?? queryState;

  const controlled = activeIdProp !== undefined;
  const [activeState, setActiveState] = useState<string | null>(defaultActiveId ?? null);
  const stored = controlled ? activeIdProp : activeState;
  // The id last reported to the caller: a controlled id that differs is the caller's own choice.
  const [reported, setReported] = useState<string | null>(null);
  const [moved, setMoved] = useState(defaultActiveId != null);
  const userMoved = moved || (controlled && stored !== null && stored !== reported);
  const activeId = resolveActive(layout.ids, stored, {
    moved: userMoved,
    filtering: query.trim() !== '',
  });

  const latest = useRef({ onActiveIdChange, onSelect, onValueChange });
  // A layout effect: a key press between a commit and its passive effects must reach the
  // handlers of that commit, not the previous render's.
  useLayoutEffect(() => {
    latest.current = { onActiveIdChange, onSelect, onValueChange };
  });

  // Uncontrolled: remember the fallback (during render, so the stored id never resurrects).
  if (!controlled && activeId !== activeState) setActiveState(activeId);
  // Controlled: tell the caller the fallback.
  useEffect(() => {
    if (controlled && activeId !== stored) {
      // eslint-disable-next-line react-hooks/set-state-in-effect -- records what the caller was told, in step with the callback
      setReported(activeId);
      latest.current.onActiveIdChange?.(activeId);
    }
  }, [controlled, activeId, stored]);

  const source = useRef<'key' | 'pointer'>('key');
  const pointer = useRef<{ x: number; y: number } | null>(null);

  const activate = useCallback(
    (id: string, how: 'key' | 'pointer') => {
      source.current = how;
      setMoved(true);
      if (id === activeId) return;
      setActiveState(id);
      setReported(id);
      latest.current.onActiveIdChange?.(id);
    },
    [activeId],
  );
  const move = useCallback(
    (how: Move) => {
      const next = moveActive(layout.ids, activeId, how);
      if (next !== null) activate(next, 'key');
    },
    [layout, activeId, activate],
  );
  const select = useCallback(
    (id: string | null) => {
      const item = id === null ? undefined : byId.get(id);
      if (id !== null && item) latest.current.onSelect(id, item);
    },
    [byId],
  );
  const setQuery = useCallback((next: string) => {
    setQueryState(next);
    setMoved(false);
    latest.current.onValueChange?.(next);
  }, []);

  const context: CommandContextValue = {
    layout,
    listboxId,
    query,
    setQuery,
    activeId,
    multiselectable,
    selectedIds,
    move,
    activate,
    select,
    renderItem: renderItem as CommandContextValue['renderItem'],
    source,
    pointer,
  };
  return (
    <CommandContext.Provider value={context}>
      <div data-slot="command" className={cn('flex min-h-0 flex-1 flex-col', className)}>
        {children}
      </div>
    </CommandContext.Provider>
  );
}

// ---------------------------------------------------------------------------------------------
// Parts
// ---------------------------------------------------------------------------------------------

const KEY_MOVES: Readonly<Record<string, Move>> = {
  ArrowDown: 'next',
  ArrowUp: 'prev',
  Home: 'first',
  End: 'last',
};

export type CommandInputProps = Omit<
  React.ComponentProps<'input'>,
  'value' | 'defaultValue' | 'onChange' | 'type' | 'role'
> & {
  /** Rendered after the input in the same row, for example a phone-only Cancel button. */
  trailing?: React.ReactNode;
};

/**
 * Search icon and the `combobox` input, 15 px, over a hairline. Arrow Up and Down move the active
 * item (wrapping), Home and End go to the first and last, Enter selects; every other key is typed.
 */
export function CommandInput({ className, onKeyDown, trailing, ...props }: CommandInputProps) {
  const c = useCommand();
  const handleKeyDown = (event: React.KeyboardEvent<HTMLInputElement>) => {
    onKeyDown?.(event);
    if (event.defaultPrevented || event.nativeEvent.isComposing) return;
    if (event.ctrlKey || event.metaKey || event.altKey) return;
    const how = KEY_MOVES[event.key];
    if (how) {
      event.preventDefault();
      c.move(how);
    } else if (event.key === 'Enter' && c.activeId !== null) {
      event.preventDefault();
      c.select(c.activeId);
    }
  };
  return (
    <div
      data-slot="command-input-group"
      className="flex shrink-0 items-center gap-2.5 border-b border-line px-4 py-3.5"
    >
      <Icon icon={Search} className="shrink-0 text-fg-3" />
      <input
        data-slot="command-input"
        autoComplete="off"
        autoCorrect="off"
        spellCheck={false}
        {...props}
        role="combobox"
        aria-expanded="true"
        aria-autocomplete="list"
        aria-controls={c.listboxId}
        {...(c.activeId === null
          ? {}
          : { 'aria-activedescendant': optionDomId(c.listboxId, c.activeId) })}
        value={c.query}
        onChange={(event) => {
          c.setQuery(event.target.value);
        }}
        onKeyDown={handleKeyDown}
        className={cn(
          'min-w-0 flex-1 border-0 bg-transparent p-0 text-[15px] text-fg outline-none placeholder:text-fg-3',
          className,
        )}
      />
      {trailing}
    </div>
  );
}

/**
 * The scrolling region around a listbox. It is focusable (tabIndex 0) because a scrollable
 * region must be reachable by keyboard (axe `scrollable-region-focusable`); it sits outside the
 * listbox because a focusable element cannot be a child of one. The input keeps the keyboard:
 * arrow keys move the active item, not the scroll. Pressing on an option never takes focus.
 */
const SCROLL_AREA =
  'min-h-0 flex-1 overflow-y-auto overscroll-contain p-1.5 outline-none focus-visible:[box-shadow:var(--ring-focus)]';

/** A `role="group"` section; name it with `aria-labelledby` (the id of its `CommandGroupLabel`). */
export function CommandGroup({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="command-group"
      role="group"
      className={cn('not-last:mb-1', className)}
      {...props}
    />
  );
}

/** The visible group label (the mockup's `.grp`), the group's accessible name. */
export function CommandGroupLabel({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="command-group-label"
      className={cn(
        'flex h-7 items-end px-2 pb-1 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase select-none',
        className,
      )}
      {...props}
    />
  );
}

const ITEM =
  'flex min-h-9.5 min-w-0 cursor-default items-center gap-2.5 rounded-[7px] px-2 py-1.75 text-md text-fg select-none data-highlighted:bg-hover [&>[data-slot=icon]]:shrink-0 [&>[data-slot=icon]]:text-fg-3';

export interface CommandItemProps extends React.ComponentProps<'div'> {
  /** The active option: `aria-selected` and `data-highlighted` (`bg-hover`). */
  active?: boolean;
}

/** An `option`. Active is `bg-hover` with `--fg` text. */
export function CommandItem({ active = false, className, ...props }: CommandItemProps) {
  return (
    <div
      data-slot="command-item"
      role="option"
      aria-selected={active}
      {...(active ? { 'data-highlighted': '' } : {})}
      className={cn(ITEM, className)}
      {...props}
    />
  );
}

/** Shown only while there are no items; a polite live region that stays mounted. Put the message in its children. */
export function CommandEmpty({ className, children, ...props }: React.ComponentProps<'div'>) {
  const c = useCommand();
  return (
    <div
      data-slot="command-empty"
      aria-live="polite"
      aria-atomic="true"
      className={cn('text-md text-fg-3 not-empty:px-4 not-empty:py-6', className)}
      {...props}
    >
      {c.layout.ids.length === 0 ? children : null}
    </div>
  );
}

/**
 * A polite live region for "Searching…" and "N results". Visually hidden by default (the count
 * is for assistive technology); override with `className` to show it. The element stays mounted;
 * change its children.
 */
export function CommandStatus({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="command-status"
      role="status"
      aria-live="polite"
      aria-atomic="true"
      className={cn('sr-only', className)}
      {...props}
    />
  );
}

/** Key hints along the bottom edge (the mockup's `.foot`). */
export function CommandFooter({ className, ...props }: React.ComponentProps<'div'>) {
  return (
    <div
      data-slot="command-footer"
      className={cn(
        'flex shrink-0 items-center gap-3.5 border-t border-line px-3.5 py-2 text-xs text-fg-3',
        className,
      )}
      {...props}
    />
  );
}

// ---------------------------------------------------------------------------------------------
// The list
// ---------------------------------------------------------------------------------------------

/** Above this many items `CommandList` virtualises (unless told otherwise). */
export const COMMAND_VIRTUALIZE_ABOVE = 50;

export interface CommandListProps extends Omit<React.ComponentProps<'div'>, 'children'> {
  /** `'auto'` (default) virtualises above 50 items. */
  virtualize?: 'auto' | boolean;
  /** Height of one item row in px when virtualised; default 38 (the palette row). */
  itemHeight?: number;
  /** Height of one group-label row in px when virtualised; default 28. */
  labelHeight?: number;
  /** Rows rendered beyond the visible ones on each side when virtualised; default 8. */
  overscan?: number;
}

/** What an option needs besides its content: id, state, size in set and the pointer and click handlers. */
function useOptionProps() {
  const c = useCommand();
  const total = c.layout.ids.length;
  return (id: string, flat: number) => ({
    id: optionDomId(c.listboxId, id),
    active: id === c.activeId,
    'aria-selected': c.multiselectable ? c.selectedIds?.has(id) === true : id === c.activeId,
    'aria-setsize': total,
    'aria-posinset': flat + 1,
    onClick: () => {
      c.activate(id, 'pointer');
      c.select(id);
    },
    onPointerMove: (event: React.PointerEvent) => {
      // A scroll under a still pointer re-dispatches at the same position: not a move.
      const last = c.pointer.current;
      c.pointer.current = { x: event.clientX, y: event.clientY };
      if (last && last.x === event.clientX && last.y === event.clientY) return;
      if (id !== c.activeId) c.activate(id, 'pointer');
    },
  });
}

/** The `listbox`: give it an `aria-label`. Renders the groups and, in them, the options. */
export function CommandList({
  virtualize = 'auto',
  itemHeight,
  labelHeight,
  overscan,
  ...props
}: CommandListProps) {
  const c = useCommand();
  const virtual =
    virtualize === 'auto' ? c.layout.ids.length > COMMAND_VIRTUALIZE_ABOVE : virtualize;
  if (!virtual) return <PlainRows {...props} />;
  return (
    <VirtualRows
      {...props}
      {...(itemHeight === undefined ? {} : { itemHeight })}
      {...(labelHeight === undefined ? {} : { labelHeight })}
      {...(overscan === undefined ? {} : { overscan })}
    />
  );
}

type ListboxProps = Omit<
  CommandListProps,
  'virtualize' | 'itemHeight' | 'labelHeight' | 'overscan'
>;

const listboxProps = (c: CommandContextValue) => ({
  id: c.listboxId,
  role: 'listbox' as const,
  'aria-multiselectable': c.multiselectable ? true : undefined,
  'data-slot': 'command-list',
  // Pressing an option must not move focus out of the input.
  onMouseDown: (event: React.MouseEvent) => {
    event.preventDefault();
  },
});

function PlainRows({ className, ...props }: ListboxProps) {
  const c = useCommand();
  const optionProps = useOptionProps();
  const { activeId, source } = c;
  useEffect(() => {
    if (activeId === null || source.current === 'pointer') return;
    const option = document.getElementById(optionDomId(c.listboxId, activeId));
    // jsdom has no scrollIntoView.
    // eslint-disable-next-line @typescript-eslint/no-unnecessary-condition
    option?.scrollIntoView?.({ block: 'nearest' });
  }, [activeId, c.listboxId, source]);

  return (
    // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrollable region must be focusable (axe)
    <div data-slot="command-scroll" tabIndex={0} className={SCROLL_AREA}>
      <div {...props} {...listboxProps(c)} {...(className === undefined ? {} : { className })}>
        {c.layout.groups.map((group, g) => {
          const base = c.layout.rows[(c.layout.groupStart[g] ?? 0) + 1]?.item ?? 0;
          const labelId = groupLabelDomId(c.listboxId, group.id);
          return (
            <CommandGroup key={group.id} aria-labelledby={labelId}>
              <CommandGroupLabel id={labelId}>{group.label}</CommandGroupLabel>
              {group.items.map((item, i) => (
                <CommandItem key={item.id} {...optionProps(item.id, base + i)}>
                  {c.renderItem(item, { active: item.id === activeId })}
                </CommandItem>
              ))}
            </CommandGroup>
          );
        })}
      </div>
    </div>
  );
}

/**
 * The list for more than about 50 items. Fixed-height rows are laid out by
 * `@tanstack/react-virtual` over the flattened rows (a label row per group, an item row per item);
 * only the visible window and a small overscan are in the DOM. Groups are kept: each group with a
 * row in the window is a `role="group"` section positioned at the group's start, always with its
 * label, so every rendered option has a labelled group, and options carry `aria-setsize` and
 * `aria-posinset` for the whole list. The active option is scrolled into the window.
 */
function VirtualRows({
  itemHeight = 38,
  labelHeight = 28,
  overscan = 8,
  className,
  style,
  ...props
}: ListboxProps & Pick<CommandListProps, 'itemHeight' | 'labelHeight' | 'overscan'>) {
  const c = useCommand();
  const optionProps = useOptionProps();
  const { layout, activeId, source } = c;
  const [scroller, setScroller] = useState<HTMLDivElement | null>(null);

  const getItemKey = useCallback(
    (row: number) => {
      const r = layout.rows[row];
      if (!r) return row;
      return r.kind === 'label'
        ? `g:${layout.groups[r.group]?.id ?? ''}`
        : `i:${layout.ids[r.item] ?? ''}`;
    },
    [layout],
  );
  // eslint-disable-next-line react-hooks/incompatible-library -- TanStack Virtual's documented hook; its result is not passed to memoised children
  const virtualizer = useVirtualizer({
    count: layout.rows.length,
    getScrollElement: () => scroller,
    estimateSize: (i) => (layout.rows[i]?.kind === 'label' ? labelHeight : itemHeight),
    getItemKey,
    overscan,
  });

  useEffect(() => {
    if (activeId === null || source.current === 'pointer') return;
    const row = layout.itemRow[layout.ids.indexOf(activeId)];
    if (row === undefined) return;
    // The first item of a group scrolls its label into view with it.
    const target = layout.rows[row - 1]?.kind === 'label' ? row - 1 : row;
    virtualizer.scrollToIndex(target, { align: 'auto' });
  }, [activeId, layout, virtualizer, source]);

  const tops = useMemo(() => {
    let top = 0;
    return layout.groups.map((group) => {
      const at = top;
      top += labelHeight + group.items.length * itemHeight;
      return at;
    });
  }, [layout, itemHeight, labelHeight]);

  const totalSize = virtualizer.getTotalSize();
  const visible = virtualizer.getVirtualItems();
  const first = visible[0]?.index ?? 0;
  const last = visible[visible.length - 1]?.index ?? -1;

  const groups: React.ReactNode[] = [];
  layout.groups.forEach((group, g) => {
    const start = layout.groupStart[g] ?? 0;
    const end = start + group.items.length; // the group's last row
    if (end < first || start > last) return;
    const fromItem = Math.max(first, start + 1) - (start + 1);
    const toItem = Math.min(last, end) - (start + 1);
    const base = layout.rows[start + 1]?.item ?? 0;
    const labelId = groupLabelDomId(c.listboxId, group.id);
    const rows: React.ReactNode[] = [];
    for (let i = fromItem; i <= toItem; i += 1) {
      const item = group.items[i];
      if (item === undefined) continue;
      rows.push(
        <CommandItem
          key={item.id}
          {...optionProps(item.id, base + i)}
          style={{ height: itemHeight }}
        >
          {c.renderItem(item, { active: item.id === activeId })}
        </CommandItem>,
      );
    }
    groups.push(
      <CommandGroup
        key={group.id}
        aria-labelledby={labelId}
        style={{
          position: 'absolute',
          top: tops[g] ?? 0,
          left: 0,
          width: '100%',
          height: labelHeight + group.items.length * itemHeight,
        }}
      >
        <CommandGroupLabel id={labelId} style={{ height: labelHeight }}>
          {group.label}
        </CommandGroupLabel>
        <div role="presentation" style={{ height: fromItem * itemHeight }} />
        {rows}
      </CommandGroup>,
    );
  });

  return (
    <div
      ref={setScroller}
      data-slot="command-scroll"
      // eslint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrollable region must be focusable (axe)
      tabIndex={0}
      className={SCROLL_AREA}
      style={{ height: Math.min(totalSize + 12, 384), flex: 'none' }}
    >
      <div
        {...props}
        {...listboxProps(c)}
        className={cn('relative w-full', className)}
        style={{ ...style, height: totalSize }}
      >
        {groups}
      </div>
    </div>
  );
}
