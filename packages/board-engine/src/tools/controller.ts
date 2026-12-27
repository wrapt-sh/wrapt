import { rotatedBBox, unionRects } from '../geometry/rect.ts';
import type { Rect } from '../geometry/rect.ts';
import { fitRect, setZoomAround, zoomAround, zoomToRect } from '../geometry/viewport.ts';
import type { Size } from '../geometry/viewport.ts';
import { getMeta } from '../model/doc.ts';
import { resolveWorldRect } from '../model/items.ts';
import { typeHasText } from '../model/types.ts';
import {
  bringForward,
  bringToFront,
  deleteSelection,
  duplicateItems,
  lockItems,
  nudge,
  sendBackward,
  sendToBack,
} from '../store/commands.ts';
import { copySelection, cutSelection, pasteClipboard } from '../store/clipboard.ts';
import type { Point } from '../geometry/rect.ts';
import type { BoardStore } from '../store/store.ts';
import { CommentTool, CreateTool } from './create.ts';
import { ConnectorTool } from './connector.ts';
import { HandTool, applyWheel } from './hand.ts';
import { keyToAction } from './keymap.ts';
import type { Action } from './keymap.ts';
import { PenTool } from './pen.ts';
import type { PenStyle } from './pen.ts';
import { SelectTool } from './select.ts';
import { isCreateTool, makeOutput } from './types.ts';
import type {
  Effect,
  KeyInput,
  PointerInput,
  Tool,
  ToolHost,
  ToolName,
  ToolOutput,
  WheelInput,
  ZoomMode,
} from './types.ts';

/** Screen padding in px around the content for "fit" and "zoom to selection". */
const FIT_PADDING = 48;
/** Zoom step of the `+` and `-` keys. */
const ZOOM_STEP = 1.25;
const DEFAULT_VIEW: Size = { width: 1440, height: 900 };

/**
 * Owns the active tool and turns input events into previews, document commands and effects for
 * the host. No DOM: the host converts events and applies the effects. The document is written only
 * by a command at the end of a gesture (one transaction) or by a keyboard command.
 */
export class ToolController implements ToolHost {
  readonly store: BoardStore;

  private readonly tools: Record<ToolName, Tool>;
  private readonly handTool: HandTool;
  private readonly penTool: PenTool;
  private current: ToolName = 'select';
  private lockedTool = false;
  private spaceHeld = false;
  private gestureTool: Tool | undefined;
  private pendingTool: ToolName | undefined;
  private size: Size = DEFAULT_VIEW;

  constructor(store: BoardStore) {
    this.store = store;
    this.handTool = new HandTool(this);
    this.penTool = new PenTool(this);
    this.tools = {
      select: new SelectTool(this),
      hand: this.handTool,
      sticky: new CreateTool(this, 'sticky'),
      text: new CreateTool(this, 'text'),
      shape: new CreateTool(this, 'shape'),
      card: new CreateTool(this, 'card'),
      frame: new CreateTool(this, 'frame'),
      connector: new ConnectorTool(this),
      comment: new CommentTool(this),
      pen: this.penTool,
    };
  }

  // ToolHost ----------------------------------------------------------------------------------

  gridSnap(): boolean {
    return getMeta(this.store.doc).get('grid') === true;
  }

  requestTool(tool: ToolName): void {
    this.pendingTool = tool;
  }

  get toolLocked(): boolean {
    return this.lockedTool;
  }

  // State -------------------------------------------------------------------------------------

  /** The active tool (the space-held pan override is not reported here). */
  get tool(): ToolName {
    return this.current;
  }

  /** Whether the pan override (Space held) is on. */
  get panning(): boolean {
    return this.spaceHeld;
  }

  /** Sets the colour and width of the next pen strokes. */
  setPenStyle(style: Partial<PenStyle>): void {
    this.penTool.setStyle(style);
  }

  /** The colour and width the pen draws with. */
  get penStyle(): Readonly<PenStyle> {
    return this.penTool.penStyle;
  }

  /** The size of the canvas in screen px, for fit and zoom commands. */
  setViewSize(size: Size): void {
    this.size = { width: size.width, height: size.height };
  }

  /** Switches tools. Any gesture in progress is abandoned; the undo step ends. */
  setTool(tool: ToolName): ToolOutput {
    const effects = this.switchTo(tool, false);
    return this.output(false, effects);
  }

  private switchTo(tool: ToolName, lock: boolean): Effect[] {
    if (tool === this.current) {
      if (lock && (isCreateTool(tool) || tool === 'connector')) this.lockedTool = true;
      return [];
    }
    this.tools[this.current].cancel();
    this.gestureTool = undefined;
    this.store.gestureEnd();
    this.current = tool;
    this.lockedTool = false;
    return [{ type: 'tool-changed', tool }];
  }

  private activeTool(): Tool {
    return this.spaceHeld ? this.handTool : this.tools[this.current];
  }

  private output(committed: boolean, effects: Effect[]): ToolOutput {
    const idle = this.activeTool().idle();
    return makeOutput(idle.preview, idle.cursor, committed, effects);
  }

  // Pointer and wheel -------------------------------------------------------------------------

  private takePendingTool(): ToolName | undefined {
    const next = this.pendingTool;
    this.pendingTool = undefined;
    return next;
  }

  pointer(input: PointerInput): ToolOutput {
    if (input.type === 'down') {
      this.gestureTool =
        this.spaceHeld || input.button === 1 ? this.handTool : this.tools[this.current];
    }
    const tool = this.gestureTool ?? this.activeTool();
    this.pendingTool = undefined;
    const out = tool.pointer(input);
    if (input.type === 'up') this.gestureTool = undefined;
    const next = this.takePendingTool();
    if (next === undefined) return out;
    const effects = [...out.effects, ...this.switchTo(next, false)];
    const idle = this.activeTool().idle();
    return makeOutput(idle.preview, idle.cursor, out.committed, effects);
  }

  /** Zooms (pinch or Cmd/Ctrl + wheel) around the cursor, or pans (trackpad scroll). */
  wheel(input: WheelInput): ToolOutput {
    applyWheel(this.store, input);
    return this.output(false, []);
  }

  // Keyboard ----------------------------------------------------------------------------------

  key(input: KeyInput): ToolOutput {
    const action = keyToAction(input);
    if (!action) return this.output(false, []);
    return this.run(action);
  }

  /** Runs an action as the keymap would (also for menu items and buttons). */
  run(action: Action): ToolOutput {
    const store = this.store;
    const gesture = this.gestureTool?.active === true;
    if (action.type === 'pan-hold') {
      if (action.down) {
        if (!gesture) this.spaceHeld = true;
      } else {
        this.spaceHeld = false;
      }
      return this.output(false, []);
    }
    if (action.type === 'escape') {
      if (gesture) {
        this.gestureTool?.cancel();
        this.gestureTool = undefined;
        return this.output(false, []);
      }
      if (this.current !== 'select') return this.output(false, this.switchTo('select', false));
      store.clearSelection();
      return this.output(false, []);
    }
    // While the pointer is down only Esc and Space do anything.
    if (gesture) return this.output(false, []);
    const effects: Effect[] = [];
    let committed = false;
    switch (action.type) {
      case 'tool':
        // Pressing the key of the active create or connector tool again locks it.
        effects.push(...this.switchTo(action.tool, action.tool === this.current));
        break;
      case 'zoom':
        this.zoom(action.mode);
        effects.push({ type: 'zoom', mode: action.mode });
        break;
      case 'toggle-minimap':
        effects.push({ type: 'toggle-minimap' });
        break;
      case 'undo':
        committed = store.undo();
        break;
      case 'redo':
        committed = store.redo();
        break;
      case 'duplicate':
        committed = duplicateItems(store, store.selection).length > 0;
        break;
      case 'copy': {
        const text = copySelection(store);
        if (text !== '') effects.push({ type: 'clipboard-write', text });
        break;
      }
      case 'cut': {
        const text = cutSelection(store);
        if (text !== '') {
          effects.push({ type: 'clipboard-write', text });
          committed = true;
        }
        break;
      }
      case 'paste':
        effects.push({ type: 'paste-request' });
        break;
      case 'select-all':
        store.select(store.sortedItems().map((item) => item.id));
        break;
      case 'reorder':
        committed = this.reorder(action.op);
        break;
      case 'delete':
        store.gestureEnd();
        committed = deleteSelection(store).length > 0;
        store.gestureEnd();
        break;
      case 'lock': {
        const ids = [...store.selection];
        const allLocked = ids.length > 0 && ids.every((id) => store.item(id)?.lock === true);
        store.gestureEnd();
        committed = lockItems(store, ids, !allLocked).length > 0;
        store.gestureEnd();
        break;
      }
      case 'edit': {
        const id = store.selection.length === 1 ? store.selection[0] : undefined;
        const item = id === undefined ? undefined : store.item(id);
        if (id !== undefined && item && (typeHasText(item.t) || item.t === 'connector')) {
          effects.push({ type: 'edit-text', id });
        }
        break;
      }
      case 'nudge':
        committed = nudge(store, store.selection, action.dx, action.dy).length > 0;
        break;
      case 'find':
        effects.push({ type: 'find' });
        break;
      case 'shortcuts':
        effects.push({ type: 'shortcuts' });
        break;
    }
    return this.output(committed, effects);
  }

  private reorder(op: 'front' | 'back' | 'forward' | 'backward'): boolean {
    const store = this.store;
    const ids = [...store.selection];
    if (ids.length === 0) return false;
    store.gestureEnd();
    let changed: boolean;
    if (op === 'front') changed = bringToFront(store, ids);
    else if (op === 'back') changed = sendToBack(store, ids);
    else if (op === 'forward') changed = bringForward(store, ids);
    else changed = sendBackward(store, ids);
    store.gestureEnd();
    return changed;
  }

  private centre(): Point {
    return { x: this.size.width / 2, y: this.size.height / 2 };
  }

  private zoom(mode: ZoomMode): void {
    const store = this.store;
    const viewport = store.viewport;
    if (mode === 'in') {
      store.setViewport(zoomAround(viewport, this.centre(), ZOOM_STEP));
    } else if (mode === 'out') {
      store.setViewport(zoomAround(viewport, this.centre(), 1 / ZOOM_STEP));
    } else if (mode === 'reset') {
      store.setViewport(setZoomAround(viewport, this.centre(), 1));
    } else if (mode === 'fit') {
      const bounds = store.index.bounds();
      store.setViewport(bounds ? fitRect(this.size, bounds, FIT_PADDING) : { x: 0, y: 0, zoom: 1 });
    } else {
      const rects: Rect[] = [];
      for (const id of store.selection) {
        const world = resolveWorldRect(store.items(), id);
        if (world) rects.push(rotatedBBox(world));
      }
      const bounds = unionRects(rects);
      if (bounds) store.setViewport(zoomToRect(this.size, bounds, FIT_PADDING));
    }
  }

  /**
   * Pastes clipboard text (from the `clipboard-write` effect or the system clipboard) centred on
   * a world point, in one transaction. Selects the pasted items.
   */
  paste(text: string, at: Point): ToolOutput {
    const ok = pasteClipboard(this.store, text, { at });
    return this.output(ok, []);
  }
}
