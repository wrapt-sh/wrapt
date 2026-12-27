// Source: shadcn/ui tooltip (Base UI flavour).
// shadcn/ui registry (Base UI), 2026-10; restyled to the mockup (`.tip`).
import { Tooltip as BaseTooltip } from '@base-ui/react/tooltip';
import { cnState } from '../lib/cn';

/** One provider near the root gives every tooltip the same delay. */
export function TooltipProvider({ delay = 400, ...props }: BaseTooltip.Provider.Props) {
  return <BaseTooltip.Provider delay={delay} {...props} />;
}

export function Tooltip(props: BaseTooltip.Root.Props) {
  return <BaseTooltip.Root {...props} />;
}

/** Use `render={<Button />}` to put a Button underneath. */
export function TooltipTrigger(props: BaseTooltip.Trigger.Props) {
  return <BaseTooltip.Trigger data-slot="tooltip-trigger" {...props} />;
}

export interface TooltipContentProps extends BaseTooltip.Popup.Props {
  side?: BaseTooltip.Positioner.Props['side'];
  align?: BaseTooltip.Positioner.Props['align'];
  sideOffset?: BaseTooltip.Positioner.Props['sideOffset'];
}

/** The tip. It adds information; a control's name must not live only here. */
export function TooltipContent({
  className,
  side = 'top',
  align = 'center',
  sideOffset = 6,
  ...props
}: TooltipContentProps) {
  return (
    <BaseTooltip.Portal>
      <BaseTooltip.Positioner
        side={side}
        align={align}
        sideOffset={sideOffset}
        className="z-(--z-popover)"
      >
        <BaseTooltip.Popup
          data-slot="tooltip-content"
          role="tooltip"
          className={cnState(
            'rounded-sm border border-line-2 bg-surface px-2.25 py-1.5 text-sm leading-snug text-fg shadow-md transition-opacity duration-(--dur-fast) data-ending-style:opacity-0 data-starting-style:opacity-0',
            className,
          )}
          {...props}
        />
      </BaseTooltip.Positioner>
    </BaseTooltip.Portal>
  );
}
