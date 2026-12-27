import { Tooltip, TooltipContent, TooltipTrigger } from '@wrapt/ui';
import type { ReactElement, ReactNode } from 'react';

/** The rail's square control (mockup `.rail-btn`, 34 px); the active one gets `--rail-on`. */
export const RAIL_ITEM =
  'relative flex size-[34px] flex-none items-center justify-center rounded-md text-fg-2 hover:bg-hover hover:text-fg focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-accent data-[status=active]:bg-rail-on data-[status=active]:text-fg';

/** Where a live dot or a count sits on a rail item (mockup `.rail-btn .live`). */
export const RAIL_DOT = 'absolute top-[7px] right-[7px] flex';

/**
 * A tooltip to the right of a rail control, on hover and on keyboard focus (the mockup's
 * `data-tip`). The control keeps its own accessible name; the tip adds no second one.
 */
export function RailTip({ tip, children }: { tip: ReactNode; children: ReactElement }) {
  return (
    <Tooltip>
      <TooltipTrigger delay={300} render={children} />
      <TooltipContent
        side="right"
        sideOffset={8}
        className="border-transparent bg-fg px-2 py-1 text-sm font-medium whitespace-nowrap text-bg"
      >
        {tip}
      </TooltipContent>
    </Tooltip>
  );
}
