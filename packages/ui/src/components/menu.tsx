// Source: shadcn/ui dropdown-menu (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (palette items, `.eyebrow`).
import { Menu as BaseMenu } from '@base-ui/react/menu';
import { Check, ChevronRight, type LucideIcon } from 'lucide-react';
import { Icon } from '../glyphs/icon';
import { cn, cnState } from '../lib/cn';

/** A zero-size rectangle at a point, for `MenuContent anchor` (a context menu opens at the cursor). */
export interface VirtualAnchor {
  getBoundingClientRect: () => {
    x: number;
    y: number;
    width: number;
    height: number;
    top: number;
    right: number;
    bottom: number;
    left: number;
  };
}

export function virtualAnchor(x: number, y: number): VirtualAnchor {
  const rect = { x, y, width: 0, height: 0, top: y, right: x, bottom: y, left: x };
  return { getBoundingClientRect: () => rect };
}

export function Menu(props: BaseMenu.Root.Props) {
  return <BaseMenu.Root {...props} />;
}

/** Use `render={<Button />}` to put a Button underneath. */
export function MenuTrigger(props: BaseMenu.Trigger.Props) {
  return <BaseMenu.Trigger data-slot="menu-trigger" {...props} />;
}

export function MenuContent({
  className,
  side = 'bottom',
  align = 'start',
  sideOffset = 4,
  anchor,
  ...props
}: BaseMenu.Popup.Props & {
  side?: BaseMenu.Positioner.Props['side'];
  align?: BaseMenu.Positioner.Props['align'];
  sideOffset?: BaseMenu.Positioner.Props['sideOffset'];
  /** Open at a point or element instead of the trigger, e.g. `virtualAnchor(x, y)`. */
  anchor?: BaseMenu.Positioner.Props['anchor'];
}) {
  return (
    <BaseMenu.Portal>
      <BaseMenu.Positioner
        side={side}
        align={align}
        sideOffset={sideOffset}
        anchor={anchor}
        className="z-(--z-popover) outline-none"
      >
        <BaseMenu.Popup
          data-slot="menu-content"
          className={cnState(
            'min-w-45 rounded-[10px] border border-line-2 bg-surface p-1.25 text-fg shadow-md outline-none transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0',
            className,
          )}
          {...props}
        />
      </BaseMenu.Positioner>
    </BaseMenu.Portal>
  );
}

/**
 * Item row: 28 px, an optional leading `Icon` (drawn in `--fg-3`, a UI graphic) and an optional
 * `MenuShortcut`. The highlighted item is `bg-hover` with `--fg` text; never `--fg-3` text.
 */
const ITEM =
  'flex h-control cursor-default items-center gap-2 rounded-sm px-2.5 text-[13.5px] text-fg -outline-offset-2 select-none data-disabled:opacity-50 data-highlighted:bg-hover data-highlighted:text-fg [&>[data-slot=icon]]:shrink-0 [&>[data-slot=icon]]:text-fg-3';

export type MenuItemProps = BaseMenu.Item.Props & {
  /** Leading glyph, drawn in `--fg-3`. */
  icon?: LucideIcon;
  /** Right-aligned plain-text hint such as the key of a shortcut: 'S', 'Alt F', 'Shift S'. */
  hint?: string;
  /** The `aria-keyshortcuts` value when the hint is a real shortcut, e.g. 'Alt+F'. */
  keys?: string;
  /** Marks the current value with a check at the right. */
  checked?: boolean;
};

function ItemExtras({
  hint,
  checked,
}: {
  hint?: string | undefined;
  checked?: boolean | undefined;
}) {
  return (
    <>
      {hint !== undefined && (
        <MenuShortcut>
          <span data-slot="menu-item-hint" className="font-mono text-2xs text-fg-2">
            {hint}
          </span>
        </MenuShortcut>
      )}
      {checked === true && (
        <span
          data-slot="menu-item-check"
          className={cn('flex shrink-0 text-fg-2', hint === undefined && 'ml-auto')}
        >
          <Icon icon={Check} size={14} />
        </span>
      )}
    </>
  );
}

export function MenuItem({
  className,
  icon,
  hint,
  keys,
  checked,
  children,
  ...props
}: MenuItemProps) {
  return (
    <BaseMenu.Item
      data-slot="menu-item"
      aria-keyshortcuts={keys}
      data-checked={checked === true ? '' : undefined}
      className={cnState(ITEM, className)}
      {...props}
    >
      {icon && <Icon icon={icon} />}
      {children}
      <ItemExtras hint={hint} checked={checked} />
    </BaseMenu.Item>
  );
}

/** A nested menu. Put a `MenuSubTrigger` and a `MenuSubContent` inside. */
export function MenuSub(props: BaseMenu.SubmenuRoot.Props) {
  return <BaseMenu.SubmenuRoot {...props} />;
}

/** The row that opens a submenu: ArrowRight, Enter or hover; ArrowLeft or Escape closes it. */
export function MenuSubTrigger({
  className,
  icon,
  hint,
  children,
  ...props
}: BaseMenu.SubmenuTrigger.Props & { icon?: LucideIcon; hint?: string }) {
  return (
    <BaseMenu.SubmenuTrigger
      data-slot="menu-sub-trigger"
      className={cnState(cn(ITEM, 'data-popup-open:bg-hover'), className)}
      {...props}
    >
      {icon && <Icon icon={icon} />}
      {children}
      {hint !== undefined && (
        <MenuShortcut>
          <span data-slot="menu-item-hint" className="font-mono text-2xs text-fg-2">
            {hint}
          </span>
        </MenuShortcut>
      )}
      <Icon
        icon={ChevronRight}
        size={14}
        className={cn('shrink-0 text-fg-3', hint === undefined && 'ml-auto')}
      />
    </BaseMenu.SubmenuTrigger>
  );
}

/** The submenu popup: to the right of its trigger, first row level with the trigger. */
export function MenuSubContent({
  className,
  side = 'right',
  align = 'start',
  sideOffset = 2,
  alignOffset = -5,
  ...props
}: BaseMenu.Popup.Props & {
  side?: BaseMenu.Positioner.Props['side'];
  align?: BaseMenu.Positioner.Props['align'];
  sideOffset?: BaseMenu.Positioner.Props['sideOffset'];
  alignOffset?: BaseMenu.Positioner.Props['alignOffset'];
}) {
  return (
    <BaseMenu.Portal>
      <BaseMenu.Positioner
        side={side}
        align={align}
        sideOffset={sideOffset}
        alignOffset={alignOffset}
        className="z-(--z-popover) outline-none"
      >
        <BaseMenu.Popup
          data-slot="menu-sub-content"
          className={cnState(
            'min-w-45 rounded-[10px] border border-line-2 bg-surface p-1.25 text-fg shadow-md outline-none transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0',
            className,
          )}
          {...props}
        />
      </BaseMenu.Positioner>
    </BaseMenu.Portal>
  );
}

/** The right-aligned shortcut slot; put a `Kbd` inside. */
export function MenuShortcut({ className, ...props }: React.ComponentProps<'span'>) {
  return (
    <span
      data-slot="menu-shortcut"
      className={cn('ml-auto flex items-center', className)}
      {...props}
    />
  );
}

export function MenuCheckboxItem({ className, children, ...props }: BaseMenu.CheckboxItem.Props) {
  return (
    <BaseMenu.CheckboxItem
      data-slot="menu-checkbox-item"
      className={cnState(ITEM, className)}
      {...props}
    >
      <span className="flex size-4 shrink-0 items-center justify-center text-fg-2">
        <BaseMenu.CheckboxItemIndicator>
          <Icon icon={Check} size={14} />
        </BaseMenu.CheckboxItemIndicator>
      </span>
      {children}
    </BaseMenu.CheckboxItem>
  );
}

export function MenuRadioGroup(props: BaseMenu.RadioGroup.Props) {
  return <BaseMenu.RadioGroup data-slot="menu-radio-group" {...props} />;
}

export function MenuRadioItem({ className, children, ...props }: BaseMenu.RadioItem.Props) {
  return (
    <BaseMenu.RadioItem data-slot="menu-radio-item" className={cnState(ITEM, className)} {...props}>
      <span className="flex size-4 shrink-0 items-center justify-center text-fg-2">
        <BaseMenu.RadioItemIndicator>
          <Icon icon={Check} size={14} />
        </BaseMenu.RadioItemIndicator>
      </span>
      {children}
    </BaseMenu.RadioItem>
  );
}

export function MenuGroup(props: BaseMenu.Group.Props) {
  return <BaseMenu.Group data-slot="menu-group" {...props} />;
}

/** A group label in the eyebrow style, on the popup surface. */
export function MenuGroupLabel({ className, ...props }: BaseMenu.GroupLabel.Props) {
  return (
    <BaseMenu.GroupLabel
      data-slot="menu-group-label"
      className={cnState(
        'px-2 pt-1.5 pb-1 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase',
        className,
      )}
      {...props}
    />
  );
}

export function MenuSeparator({ className, ...props }: BaseMenu.Separator.Props) {
  return (
    <BaseMenu.Separator
      data-slot="menu-separator"
      className={cnState('-mx-1 my-1 h-px bg-line', className)}
      {...props}
    />
  );
}
