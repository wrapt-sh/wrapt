// Source: shadcn/ui select (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.select`, final override).
import { Select as BaseSelect } from '@base-ui/react/select';
import { Check, ChevronsUpDown } from 'lucide-react';
import { Icon } from '../glyphs/icon';
import { cnState } from '../lib/cn';

/** Pass `items` ({ label, value }[]) so the trigger can show the label of the chosen value. */
export function Select<Value, Multiple extends boolean | undefined = false>(
  props: BaseSelect.Root.Props<Value, Multiple>,
) {
  return <BaseSelect.Root {...props} />;
}

/** The field label. Alternatively give the trigger an `aria-label`. */
export function SelectLabel({ className, ...props }: BaseSelect.Label.Props) {
  return (
    <BaseSelect.Label
      data-slot="select-label"
      className={cnState('text-sm font-medium text-fg-2', className)}
      {...props}
    />
  );
}

/** Like Input: `--line-control` border, accent border and ring on focus, `aria-invalid` is bad. */
export function SelectTrigger({ className, children, ...props }: BaseSelect.Trigger.Props) {
  return (
    <BaseSelect.Trigger
      data-slot="select-trigger"
      className={cnState(
        'flex h-control min-w-0 items-center justify-between gap-2 rounded-[7px] border border-line-control bg-surface px-2.25 text-md text-fg outline-none select-none hover:border-fg-3 focus:border-accent focus:[box-shadow:var(--ring-focus)] data-disabled:cursor-default data-disabled:opacity-50 aria-invalid:border-bad aria-invalid:focus:border-accent',
        className,
      )}
      {...props}
    >
      {children}
      <BaseSelect.Icon className="text-fg-3">
        <Icon icon={ChevronsUpDown} size={14} />
      </BaseSelect.Icon>
    </BaseSelect.Trigger>
  );
}

export function SelectValue({ className, ...props }: BaseSelect.Value.Props) {
  return (
    <BaseSelect.Value
      data-slot="select-value"
      className={cnState('truncate data-placeholder:text-fg-3', className)}
      {...props}
    />
  );
}

export function SelectContent({
  className,
  children,
  sideOffset = 4,
  ...props
}: BaseSelect.Popup.Props & { sideOffset?: BaseSelect.Positioner.Props['sideOffset'] }) {
  return (
    <BaseSelect.Portal>
      <BaseSelect.Positioner
        sideOffset={sideOffset}
        alignItemWithTrigger={false}
        className="z-(--z-popover) outline-none select-none"
      >
        <BaseSelect.Popup
          data-slot="select-content"
          className={cnState(
            'min-w-(--anchor-width) origin-(--transform-origin) rounded-[10px] border border-line-2 bg-surface p-1.25 text-fg shadow-md outline-none transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0',
            className,
          )}
          {...props}
        >
          <BaseSelect.List className="max-h-(--available-height) overflow-y-auto">
            {children}
          </BaseSelect.List>
        </BaseSelect.Popup>
      </BaseSelect.Positioner>
    </BaseSelect.Portal>
  );
}

export function SelectItem({ className, children, ...props }: BaseSelect.Item.Props) {
  return (
    <BaseSelect.Item
      data-slot="select-item"
      className={cnState(
        'grid h-control cursor-default grid-cols-[1rem_1fr] items-center gap-2 rounded-sm px-2 text-md text-fg -outline-offset-2 select-none data-disabled:opacity-50 data-highlighted:bg-hover data-highlighted:text-fg',
        className,
      )}
      {...props}
    >
      <BaseSelect.ItemIndicator className="col-start-1 flex text-fg-2">
        <Icon icon={Check} size={14} />
      </BaseSelect.ItemIndicator>
      <BaseSelect.ItemText className="col-start-2 truncate">{children}</BaseSelect.ItemText>
    </BaseSelect.Item>
  );
}

export function SelectGroup(props: BaseSelect.Group.Props) {
  return <BaseSelect.Group data-slot="select-group" {...props} />;
}

/** A group label in the eyebrow style. */
export function SelectGroupLabel({ className, ...props }: BaseSelect.GroupLabel.Props) {
  return (
    <BaseSelect.GroupLabel
      data-slot="select-group-label"
      className={cnState(
        'px-2 pt-1.5 pb-1 text-2xs font-medium tracking-eyebrow text-fg-3 uppercase',
        className,
      )}
      {...props}
    />
  );
}

export function SelectSeparator({ className, ...props }: BaseSelect.Separator.Props) {
  return (
    <BaseSelect.Separator
      data-slot="select-separator"
      className={cnState('-mx-1 my-1 h-px bg-line', className)}
      {...props}
    />
  );
}
