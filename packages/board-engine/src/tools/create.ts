import type { Point, Rect } from '../geometry/rect.ts';
import { createItem } from '../store/commands.ts';
import { ITEM_KIND_INFO, typeHasText } from '../model/types.ts';
import type { ItemType } from '../model/types.ts';
import {
  DRAG_THRESHOLD,
  emptyPreview,
  makeOutput,
  rectFromPoints,
  screenDistance,
} from './types.ts';
import type { CreateToolName, Effect, PointerInput, Tool, ToolHost, ToolOutput } from './types.ts';

function sizeOf(type: ItemType): { w: number; h: number } {
  const { w, h } = ITEM_KIND_INFO[type];
  return { w, h };
}

/** Default sizes of a clicked item (the same as the defaults of `createItem`). */
export const CREATE_SIZES: Record<CreateToolName, { w: number; h: number }> = {
  sticky: sizeOf('sticky'),
  text: sizeOf('text'),
  shape: sizeOf('shape'),
  card: sizeOf('card'),
  frame: sizeOf('frame'),
};

interface Press {
  startWorld: Point;
  startScreen: Point;
  dragging: boolean;
}

/**
 * Sticky, text, shape, card and frame tools. A click places a default-size item centred on the
 * point; a drag sizes it with a ghost; release creates exactly one item (one transaction), selects
 * it, asks for text editing when the type carries text and returns to the select tool unless the
 * tool is locked (Shift held on release, or the tool key pressed twice).
 */
export class CreateTool implements Tool {
  private press: Press | undefined;

  constructor(
    private readonly host: ToolHost,
    private readonly type: CreateToolName,
  ) {}

  get active(): boolean {
    return this.press !== undefined;
  }

  idle(): ToolOutput {
    return makeOutput(null, 'crosshair');
  }

  cancel(): ToolOutput {
    this.press = undefined;
    return this.idle();
  }

  private ghost(press: Press, world: Point): ToolOutput {
    const rect = rectFromPoints(press.startWorld, world);
    const preview = emptyPreview();
    preview.ghosts.push({ id: null, rect, rotation: 0 });
    return makeOutput(preview, 'crosshair');
  }

  pointer(input: PointerInput): ToolOutput {
    if (input.type === 'down') {
      if (input.button !== 0) return this.idle();
      this.press = { startWorld: input.world, startScreen: input.screen, dragging: false };
      return this.idle();
    }
    const press = this.press;
    if (!press) return this.idle();
    if (input.type === 'move') {
      if (!press.dragging && screenDistance(press.startScreen, input.screen) > DRAG_THRESHOLD) {
        press.dragging = true;
      }
      return press.dragging ? this.ghost(press, input.world) : this.idle();
    }
    if (input.type !== 'up') return this.idle();
    this.press = undefined;
    const store = this.host.store;
    let rect: Rect;
    if (press.dragging) {
      rect = rectFromPoints(press.startWorld, input.world);
    } else {
      const size = CREATE_SIZES[this.type];
      rect = {
        x: press.startWorld.x - size.w / 2,
        y: press.startWorld.y - size.h / 2,
        w: size.w,
        h: size.h,
      };
    }
    // A drag with no area (a line) is a click.
    if (rect.w < 1 || rect.h < 1) {
      const size = CREATE_SIZES[this.type];
      rect = {
        x: press.startWorld.x - size.w / 2,
        y: press.startWorld.y - size.h / 2,
        w: size.w,
        h: size.h,
      };
    }
    store.gestureEnd();
    const id = createItem(store, this.type, rect);
    store.gestureEnd();
    const effects: Effect[] = [];
    if (id !== undefined) {
      store.select([id]);
      const item = store.item(id);
      if (item && typeHasText(item.t)) effects.push({ type: 'edit-text', id });
    }
    if (!input.shift && !this.host.toolLocked) this.host.requestTool('select');
    return makeOutput(null, 'crosshair', id !== undefined, effects);
  }
}

/** The comment tool: a click asks the host to open a comment thread at that point. */
export class CommentTool implements Tool {
  private down = false;

  constructor(private readonly host: ToolHost) {}

  get active(): boolean {
    return this.down;
  }

  idle(): ToolOutput {
    return makeOutput(null, 'crosshair');
  }

  cancel(): ToolOutput {
    this.down = false;
    return this.idle();
  }

  pointer(input: PointerInput): ToolOutput {
    if (input.type === 'down') {
      this.down = input.button === 0;
      return this.idle();
    }
    if (input.type !== 'up' || !this.down) return this.idle();
    this.down = false;
    const itemId = this.host.store.index.hitTest(input.world, {
      filter: (item) => item.t !== 'frame',
    });
    const effect: Effect =
      itemId === undefined
        ? { type: 'open-comment', point: input.world }
        : { type: 'open-comment', point: input.world, itemId };
    if (!this.host.toolLocked) this.host.requestTool('select');
    return makeOutput(null, 'crosshair', false, [effect]);
  }
}
