import type { Point } from '../geometry/rect.ts';
import { panBy, zoomAround } from '../geometry/viewport.ts';
import type { BoardStore } from '../store/store.ts';
import { makeOutput } from './types.ts';
import type { PointerInput, Tool, ToolHost, ToolOutput, WheelInput } from './types.ts';

/** Drag pans the viewport. The viewport is store state, never document state. */
export class HandTool implements Tool {
  private last: Point | undefined;

  constructor(private readonly host: ToolHost) {}

  get active(): boolean {
    return this.last !== undefined;
  }

  idle(): ToolOutput {
    return makeOutput(null, this.last ? 'grabbing' : 'grab');
  }

  cancel(): ToolOutput {
    this.last = undefined;
    return this.idle();
  }

  pointer(input: PointerInput): ToolOutput {
    const store = this.host.store;
    if (input.type === 'down') {
      this.last = input.screen;
    } else if (input.type === 'move' && this.last) {
      store.setViewport(
        panBy(store.viewport, input.screen.x - this.last.x, input.screen.y - this.last.y),
      );
      this.last = input.screen;
    } else if (input.type === 'up') {
      this.last = undefined;
    }
    return this.idle();
  }
}

/** Pixels of wheel delta that double the zoom when pinching. */
const PINCH_SPEED = 0.01;

/**
 * A wheel event: pinch or Cmd/Ctrl zooms around the cursor, anything else pans like a trackpad
 * scroll.
 */
export function applyWheel(store: BoardStore, input: WheelInput): void {
  if (input.meta) {
    const factor = Math.exp(-input.deltaY * PINCH_SPEED);
    store.setViewport(zoomAround(store.viewport, input.screen, factor));
  } else {
    store.setViewport(panBy(store.viewport, -input.deltaX, -input.deltaY));
  }
}
