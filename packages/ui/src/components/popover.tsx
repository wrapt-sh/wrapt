// Source: shadcn/ui popover (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (same surface as the menu).
import { Popover as BasePopover } from '@base-ui/react/popover';
import { cnState } from '../lib/cn';

export function Popover(props: BasePopover.Root.Props) {
  return <BasePopover.Root {...props} />;
}

export function PopoverTrigger(props: BasePopover.Trigger.Props) {
  return <BasePopover.Trigger data-slot="popover-trigger" {...props} />;
}

export interface PopoverContentProps extends BasePopover.Popup.Props {
  side?: BasePopover.Positioner.Props['side'];
  align?: BasePopover.Positioner.Props['align'];
  sideOffset?: BasePopover.Positioner.Props['sideOffset'];
  /**
   * Base UI's default lets a popover that fits neither above nor below move beside its trigger. A
   * tall list that shrinks to `--available-height` instead passes `{ fallbackAxisSide: 'none' }`.
   */
  collisionAvoidance?: BasePopover.Positioner.Props['collisionAvoidance'];
}

export function PopoverContent({
  className,
  side = 'bottom',
  align = 'start',
  sideOffset = 6,
  collisionAvoidance,
  ...props
}: PopoverContentProps) {
  return (
    <BasePopover.Portal>
      <BasePopover.Positioner
        side={side}
        align={align}
        sideOffset={sideOffset}
        {...(collisionAvoidance ? { collisionAvoidance } : {})}
        className="z-(--z-popover)"
      >
        <BasePopover.Popup
          data-slot="popover-content"
          className={cnState(
            'flex w-72 flex-col gap-2 rounded-md border border-line-2 bg-surface p-3 text-base text-fg shadow-md outline-none transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0',
            className,
          )}
          {...props}
        />
      </BasePopover.Positioner>
    </BasePopover.Portal>
  );
}

export function PopoverTitle({ className, ...props }: BasePopover.Title.Props) {
  return (
    <BasePopover.Title
      data-slot="popover-title"
      className={cnState('text-base font-semibold', className)}
      {...props}
    />
  );
}

export function PopoverDescription({ className, ...props }: BasePopover.Description.Props) {
  return (
    <BasePopover.Description
      data-slot="popover-description"
      className={cnState('text-md text-fg-2', className)}
      {...props}
    />
  );
}

export function PopoverClose(props: BasePopover.Close.Props) {
  return <BasePopover.Close data-slot="popover-close" {...props} />;
}
