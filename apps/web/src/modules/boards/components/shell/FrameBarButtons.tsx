import { Button, Icon } from '@wrapt/ui';
import { PanelsTopLeft, Play } from 'lucide-react';
import type { BoardUi } from '../../canvas/board-ui';
import { frameUi, startPresenting } from '../../canvas/frames/frame-ui';
import { useCell } from '../../canvas/frames/useFrames';

/**
 * The frame controls of the board bar: Present (mockup `bd-present`, next to Share) and the switch
 * of the frame panel. The switch is not in the mockup, where the panel is always open; the plan
 * asks for it and the PR lists it as an intentional difference.
 */
export function FrameBarButtons({ ui }: { ui: BoardUi }) {
  const state = frameUi(ui);
  const open = useCell(state.panel);
  return (
    <>
      <Button
        variant="ghost"
        size="sm"
        className="h-6 gap-1 px-2 text-fg-2"
        onClick={() => {
          startPresenting(ui);
        }}
      >
        <Icon icon={Play} size={14} />
        Present
      </Button>
      <Button
        variant="ghost"
        size="icon-sm"
        className="size-6 min-w-0 text-fg-3 hover:text-fg"
        aria-label="Frames panel"
        aria-pressed={open}
        title="Frames and outline"
        onClick={() => {
          state.panel.set(!open);
        }}
      >
        <Icon icon={PanelsTopLeft} size={14} />
      </Button>
    </>
  );
}
