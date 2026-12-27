import {
  createItem,
  isHttpUrl,
  isTextWithinLimit,
  MAX_TEXT_CHARS,
  normalizeTags,
  PORTABLE_FORMAT,
  PORTABLE_FORMAT_NEW,
  keyToAction,
  screenToWorld,
  setEmbedPreview,
  setItemData,
  setZoomAround,
  toggleTag as toggleTagIn,
  urlHost,
  resizeItem,
  type Action,
  type Effect,
  type KeyInput,
  type PointerInput,
  type Point,
  type Preview,
  type Size,
  type ToolName,
  type ToolOutput,
  type WheelInput,
} from '@wrapt/board-engine';
import type { LinkPreviewResult } from '../types';
import { parsePastedRef } from './cards/paste-ref';
import { isInteractiveItem } from './edit-store';
import type { BoardSession } from './session';
import { tableStructure, type TableOp } from './table-ops';

/** The tools the board offers (BD3: the first six; BD4: frame, connector, comment; BD7a: pen). */
export const BOARD_TOOLS: readonly ToolName[] = [
  'select',
  'hand',
  'sticky',
  'text',
  'shape',
  'card',
  'pen',
  'frame',
  'connector',
  'comment',
];

/**
 * The tools of the mockup's dock that place a ready-made item with a click on the canvas: Table
 * (`B`), Embed link (`E`) and File (`U`). They live in the board UI, not in the engine: the engine
 * has nothing to track for them (a click creates one item, an upload or a link follows).
 */
export const PLACE_TOOLS = ['table', 'embed', 'file'] as const;
export type PlaceTool = (typeof PLACE_TOOLS)[number];
/** Everything the dock can be set to. */
export type BoardTool = ToolName | PlaceTool;

export function isPlaceTool(tool: string): tool is PlaceTool {
  return (PLACE_TOOLS as readonly string[]).includes(tool);
}

/** What a read-only person may still do: look around, copy and find. */
const READ_ONLY_ACTIONS: ReadonlySet<Action['type']> = new Set([
  'zoom',
  'toggle-minimap',
  'pan-hold',
  'escape',
  'shortcuts',
  'select-all',
  'copy',
  'find',
]);

export interface BoardUiState {
  tool: BoardTool;
  /** The item whose text is being edited (the text editor of T5 reads it). */
  editingId: string | null;
  minimap: boolean;
  /** The canvas size in screen px. */
  size: Size;
  readOnly: boolean;
  /**
   * Whether this person may start comment threads even while the document is read-only (a
   * commenter, ADR-0101): the Comment tool and the item menu's Comment work; edits stay blocked.
   */
  canComment: boolean;
}

/** A click of the comment tool: where, and the item under it when there is one. */
export interface CommentRequest {
  point: Point;
  itemId?: string;
}

/** The item context menu: the item it is for and where it opens (canvas px). */
export interface ItemMenuState {
  id: string;
  x: number;
  y: number;
}

export interface UploadedBoardFile {
  /** The file's id in the files service. */
  id: string;
  name: string;
}

/** What an upload is for: a picture on the canvas, or a file card (`attachment`). */
export type UploadPurpose = 'image' | 'attachment';

/** Where an embed card is being added or its link edited (the link dialog reads it). */
export type EmbedDialogState =
  { mode: 'new'; at: Point } | { mode: 'edit'; id: string; url: string };

/** The transient state of an embed card's preview (never written to the document). */
export type EmbedStatus = 'loading' | 'unavailable';

export interface BoardUiOptions {
  /** Uploads a file through the files service (the board screen binds the board key). */
  upload?: (file: File, purpose: UploadPurpose) => Promise<UploadedBoardFile>;
  /**
   * Asks the server for the preview of a link (`POST /boards/{key}/link-preview`). Called only
   * for a deliberate human action, never while rendering (ADR-0057: agents never trigger it).
   */
  linkPreview?: (url: string) => Promise<LinkPreviewResult>;
  /** Asks the person for a file (default: the browser's file picker); undefined: cancelled. */
  pickFile?: () => Promise<File | undefined>;
  /** Opens a link in a new tab (default `window.open`, without referrer). */
  openUrl?: (url: string) => void;
  /** The natural size of an image file (default: read it with the browser). */
  imageSize?: (file: File) => Promise<Size>;
  /** Tells the person something went wrong. */
  notify?: (title: string, detail?: string) => void;
  /** Opens the shortcuts sheet. */
  onShortcuts?: () => void;
  /** Writes text to the system clipboard (default `navigator.clipboard`). */
  writeClipboard?: (text: string) => Promise<void>;
  /** Reads text from the system clipboard (default `navigator.clipboard`). */
  readClipboard?: () => Promise<string>;
  /** The link that opens the board at an item (Copy link to item); the board screen builds it. */
  itemLink?: (id: string) => string;
  /** Opens the drawer of a Wrapt card's entity (a click on the card; the screen binds it). */
  openRef?: (ref: string) => void;
}

/** A click is a press and release within this many screen px. */
const CLICK_SLOP = 4;

interface BoardPress {
  id: string;
  x: number;
  y: number;
}

type Listener = () => void;

/** A value with subscribers, for `useSyncExternalStore`. */
export class Cell<T> {
  private listeners = new Set<Listener>();
  constructor(private current: T) {}
  get = (): T => this.current;
  set(next: T): void {
    if (Object.is(next, this.current)) return;
    this.current = next;
    for (const listener of Array.from(this.listeners)) listener();
  }
  subscribe = (listener: Listener): (() => void) => {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  };
}

const MAX_IMAGE_WIDTH = 480;
const MIN_IMAGE_SIDE = 40;
const FALLBACK_IMAGE: Size = { width: 240, height: 160 };

/** The size an image gets on the board: its own, at most 480 wide, never under 40 px a side. */
export function boardImageSize(natural: Size): Size {
  const { width, height } = natural;
  if (!(width > 0) || !(height > 0)) return FALLBACK_IMAGE;
  const scale = Math.min(1, MAX_IMAGE_WIDTH / width);
  return {
    width: Math.max(MIN_IMAGE_SIDE, Math.round(width * scale)),
    height: Math.max(MIN_IMAGE_SIDE, Math.round(height * scale)),
  };
}

/** The browser's file picker: resolves with the chosen file, or undefined when it is cancelled. */
function browserPickFile(): Promise<File | undefined> {
  return new Promise((resolve) => {
    const input = document.createElement('input');
    input.type = 'file';
    input.addEventListener('change', () => {
      resolve(input.files?.[0]);
    });
    input.addEventListener('cancel', () => {
      resolve(undefined);
    });
    input.click();
  });
}

async function browserImageSize(file: File): Promise<Size> {
  if (typeof createImageBitmap === 'function') {
    const bitmap = await createImageBitmap(file);
    const size = { width: bitmap.width, height: bitmap.height };
    bitmap.close();
    return size;
  }
  return FALLBACK_IMAGE;
}

/** Whether clipboard text is a board payload (`harness-board` JSON from Copy or Cut). */
export function isBoardPayload(text: string): boolean {
  if (!text.startsWith('{')) return false;
  try {
    const json = JSON.parse(text) as unknown;
    return (
      typeof json === 'object' &&
      json !== null &&
      ((json as Record<string, unknown>)['format'] === PORTABLE_FORMAT ||
        (json as Record<string, unknown>)['format'] === PORTABLE_FORMAT_NEW)
    );
  } catch {
    return false;
  }
}

/**
 * The UI model of one open board: the tool controller's outputs applied to React-visible state
 * (the active tool, the gesture preview, the editing item, the minimap switch) and the host
 * side of its effects (clipboard, text editing, shortcuts sheet). No React and no DOM, so the
 * logic is tested without a renderer; components subscribe through `useBoardUiState` and
 * `usePreview`. Everything the engine decides stays in the engine (`ToolController`): this class
 * only translates, and filters what a person may not do (a read-only person has the hand tool).
 */
export class BoardUi {
  readonly session: BoardSession;
  readonly options: BoardUiOptions;
  readonly state: Cell<BoardUiState>;
  /** The gesture preview (ghosts, guides, marquee, handles) of the last tool output. */
  readonly preview = new Cell<Preview | null>(null);
  /** The item context menu (null when closed). */
  readonly menu = new Cell<ItemMenuState | null>(null);
  /** Whether the find bar is open (`Cmd+F`); the find bar of BD4 reads and clears it. */
  readonly find = new Cell<boolean>(false);
  /**
   * The ids a delete was asked for while a frame among them holds items outside the delete: the
   * frame delete dialog reads it and answers "frame only" or "frame and items" (null when closed).
   */
  readonly frameDelete = new Cell<readonly string[] | null>(null);
  /** The last click of the comment tool, until the comment UI has taken it (then null). */
  readonly commentRequest = new Cell<CommentRequest | null>(null);
  /** The tags the find bar filters by; items without any of them are dimmed (`?tag=`). */
  readonly tagFilter = new Cell<readonly string[]>([]);
  /** The embed link dialog: adding a card, or editing one's link (null when closed). */
  readonly embedDialog = new Cell<EmbedDialogState | null>(null);
  /** The preview state of embed cards by item id: loading, or unavailable after a failure. */
  readonly embedStatus = new Cell<ReadonlyMap<string, EmbedStatus>>(new Map());
  private cursorHandler: ((cursor: string) => void) | undefined;
  private readonly pointerListeners = new Set<(world: Point | null) => void>();
  private previewKey = '';
  private gesture = false;
  private pointerWorld: Point | undefined;
  private press: BoardPress | undefined;
  private placePress: { x: number; y: number } | undefined;

  constructor(session: BoardSession, options: BoardUiOptions = {}, readOnly = false) {
    this.session = session;
    this.options = options;
    this.state = new Cell<BoardUiState>({
      tool: readOnly ? 'hand' : 'select',
      editingId: null,
      minimap: true,
      size: { width: 1440, height: 900 },
      readOnly,
      canComment: false,
    });
    if (readOnly) session.controller.setTool('hand');
  }

  private patch(change: Partial<BoardUiState>): void {
    this.state.set({ ...this.state.get(), ...change });
  }

  // Output ----------------------------------------------------------------------------------

  apply(out: ToolOutput): void {
    const key = out.preview === null ? '' : JSON.stringify(out.preview);
    if (key !== this.previewKey) {
      this.previewKey = key;
      this.preview.set(out.preview);
    }
    this.cursorHandler?.(out.cursor);
    for (const effect of out.effects) this.effect(effect);
  }

  /** Sets the function that receives the cursor of every tool output (the canvas element). */
  setCursorHandler(handler: ((cursor: string) => void) | undefined): void {
    this.cursorHandler = handler;
  }

  private effect(effect: Effect): void {
    switch (effect.type) {
      case 'edit-text': {
        const item = this.session.store.item(effect.id);
        if (!this.state.get().readOnly && isInteractiveItem(item) && !item.lock) {
          this.patch({ editingId: effect.id });
        }
        break;
      }
      case 'tool-changed':
        this.patch({ tool: effect.tool });
        break;
      case 'toggle-minimap':
        this.patch({ minimap: !this.state.get().minimap });
        break;
      case 'clipboard-write':
        void this.writeClipboard(effect.text);
        break;
      case 'paste-request':
        void this.pasteFromClipboard();
        break;
      case 'shortcuts':
        this.options.onShortcuts?.();
        break;
      case 'find':
        this.find.set(true);
        break;
      case 'open-comment':
        if (this.mayUseTool('comment')) {
          this.commentRequest.set(
            effect.itemId === undefined
              ? { point: effect.point }
              : { point: effect.point, itemId: effect.itemId },
          );
        }
        break;
      default:
        // `zoom` already moved the viewport.
        break;
    }
  }

  /** The tool's idle output: the handles of the selection, the cursor. */
  refreshIdle(): void {
    if (this.gesture || this.placing() !== null) return;
    const controller = this.session.controller;
    this.apply(controller.run({ type: 'pan-hold', down: controller.panning }));
  }

  // Input -----------------------------------------------------------------------------------

  /**
   * Calls `listener` with the world point of every pointer move over the canvas, and null when the
   * pointer leaves it (the presence cursor reads this).
   */
  onPointerWorld(listener: (world: Point | null) => void): () => void {
    this.pointerListeners.add(listener);
    return () => {
      this.pointerListeners.delete(listener);
    };
  }

  /** The pointer left the canvas. */
  pointerLeft(): void {
    for (const listener of Array.from(this.pointerListeners)) listener(null);
  }

  pointer(input: PointerInput): void {
    this.pointerWorld = input.world;
    for (const listener of Array.from(this.pointerListeners)) listener(input.world);
    this.keepReadOnlyTool();
    const placing = this.placing();
    if (placing !== null) {
      this.placePointer(placing, input);
      return;
    }
    if (input.type === 'down') {
      this.gesture = true;
      this.press = this.pressedCard(input);
    }
    this.apply(this.session.controller.pointer(input));
    if (input.type === 'up') {
      this.gesture = false;
      this.openPressedCard(input);
    }
    // The comment tool hands over to select after its click; a read-only person must not keep it.
    this.keepReadOnlyTool();
  }

  /** The Wrapt card under a plain primary press (a shift press selects, a drag moves). */
  private pressedCard(input: PointerInput): BoardPress | undefined {
    if (input.button !== 0 || input.shift || input.meta || input.alt) return undefined;
    const id = this.session.store.index.hitTest(input.world, {
      filter: (item) => item.t !== 'frame',
    });
    if (id === undefined || this.session.store.item(id)?.t !== 'ref_card') return undefined;
    return { id, x: input.screen.x, y: input.screen.y };
  }

  /** A press and release on the same Wrapt card, with no drag, opens its entity's drawer. */
  private openPressedCard(input: PointerInput): void {
    const press = this.press;
    this.press = undefined;
    if (press === undefined || this.session.controller.tool === 'comment') return;
    if (Math.hypot(input.screen.x - press.x, input.screen.y - press.y) > CLICK_SLOP) return;
    const ref = this.session.store.item(press.id)?.d['ref'];
    if (typeof ref === 'string' && ref !== '') this.options.openRef?.(ref);
  }

  wheel(input: WheelInput): void {
    this.apply(this.session.controller.wheel(input));
  }

  /**
   * Opens the frame delete question for `ids` when a frame among them (not locked) holds items
   * that are not themselves being deleted, and says so; false, with nothing asked, otherwise.
   */
  askFrameDelete(ids: readonly string[]): boolean {
    if (this.state.get().readOnly) return false;
    const store = this.session.store;
    const doomed = new Set(ids);
    const holdsItems = Array.from(doomed).some((id) => {
      const item = store.item(id);
      if (item?.t !== 'frame' || item.lock) return false;
      return store.sortedItems().some((child) => child.g[5] === id && !doomed.has(child.id));
    });
    if (holdsItems) this.frameDelete.set(Array.from(doomed));
    return holdsItems;
  }

  /** Runs an action as the keymap would, unless this person may not do it. */
  run(action: Action): void {
    if (!this.allows(action)) return;
    if (this.placing() !== null && (action.type === 'escape' || action.type === 'tool')) {
      // Escape, or another tool, leaves the placing tool; Escape does nothing more.
      this.exitPlacement();
      if (action.type === 'escape') return;
    }
    if (action.type === 'delete' && this.askFrameDelete(this.session.store.selection)) return;
    const wasGesture = this.gesture;
    this.apply(this.session.controller.run(action));
    if (action.type === 'escape' && wasGesture) this.gesture = false;
    this.keepReadOnlyTool();
  }

  // A read-only person only ever has the hand tool (Escape would switch to select, whose
  // gestures write), so every entry point puts it back before anything can mutate.
  private keepReadOnlyTool(): void {
    if (this.mayUseTool(this.session.controller.tool)) return;
    this.gesture = false;
    this.apply(this.session.controller.setTool('hand'));
  }

  /** A key as the keymap reads it (the shortcut bindings call this). */
  key(input: KeyInput): void {
    const action = keyToAction(input);
    if (action) this.run(action);
  }

  private allows(action: Action): boolean {
    if (action.type === 'tool') {
      return BOARD_TOOLS.includes(action.tool) && this.mayUseTool(action.tool);
    }
    return !this.state.get().readOnly || READ_ONLY_ACTIONS.has(action.type);
  }

  setTool(tool: BoardTool): void {
    if (isPlaceTool(tool)) {
      if (this.state.get().readOnly) return;
      this.gesture = false;
      this.apply(this.session.controller.setTool('select'));
      this.menu.set(null);
      this.patch({ tool });
      this.cursorHandler?.('crosshair');
      return;
    }
    if (!BOARD_TOOLS.includes(tool) || !this.mayUseTool(tool)) return;
    this.gesture = false;
    this.apply(this.session.controller.setTool(tool));
  }

  /** A read-only person has the hand tool; a commenter also has the Comment tool. */
  private mayUseTool(tool: ToolName): boolean {
    const { readOnly, canComment } = this.state.get();
    return !readOnly || tool === 'hand' || (tool === 'comment' && canComment);
  }

  /** Lets a read-only person start comment threads (a commenter); never any other edit. */
  setCanComment(canComment: boolean): void {
    if (canComment === this.state.get().canComment) return;
    this.patch({ canComment });
    if (!canComment && this.state.get().readOnly) {
      this.menu.set(null);
      this.keepReadOnlyTool();
    }
  }

  /** The placing tool that is active (Table, Embed link or File), or null. */
  placing(): PlaceTool | null {
    const { tool } = this.state.get();
    return isPlaceTool(tool) ? tool : null;
  }

  private exitPlacement(): void {
    this.placePress = undefined;
    this.apply(this.session.controller.setTool('select'));
    this.patch({ tool: 'select' });
  }

  // A press and release (a click) with a placing tool puts the item where it landed; a drag does
  // nothing, and none of it reaches the engine's tools.
  private placePointer(kind: PlaceTool, input: PointerInput): void {
    if (input.type === 'down' && input.button === 0) {
      this.placePress = { x: input.screen.x, y: input.screen.y };
    } else if (input.type === 'up') {
      const press = this.placePress;
      this.placePress = undefined;
      if (press === undefined) return;
      if (Math.hypot(input.screen.x - press.x, input.screen.y - press.y) > CLICK_SLOP) return;
      this.place(kind, input.world);
    }
  }

  /** Puts the item of a placing tool at `at` and returns to the select tool. */
  place(kind: PlaceTool, at: Point): void {
    if (this.state.get().readOnly) return;
    this.exitPlacement();
    if (kind === 'table') this.addTable(at);
    else if (kind === 'embed') this.embedDialog.set({ mode: 'new', at });
    else void this.chooseFile(at);
  }

  setReadOnly(readOnly: boolean): void {
    if (readOnly === this.state.get().readOnly) return;
    this.patch({ readOnly, ...(readOnly ? { editingId: null } : {}) });
    if (readOnly) this.menu.set(null);
    this.gesture = false;
    this.apply(this.session.controller.run({ type: 'escape' }));
    this.apply(this.session.controller.setTool(readOnly ? 'hand' : 'select'));
  }

  /** Sets the zoom (a preset such as 50%) about the middle of the canvas. */
  setZoom(zoom: number): void {
    const { size } = this.state.get();
    const store = this.session.store;
    store.setViewport(
      setZoomAround(store.viewport, { x: size.width / 2, y: size.height / 2 }, zoom),
    );
  }

  setSize(size: Size): void {
    const current = this.state.get().size;
    if (current.width === size.width && current.height === size.height) return;
    this.session.controller.setViewSize(size);
    this.patch({ size });
  }

  // Editing ---------------------------------------------------------------------------------

  startEditing(id: string): void {
    const item = this.session.store.item(id);
    if (this.state.get().readOnly || !isInteractiveItem(item) || item.lock) return;
    this.menu.set(null);
    this.patch({ editingId: id });
  }

  /**
   * Opens the item menu for an item (selecting it when it is not selected). False, and nothing
   * opens, for a read-only person or an item type the board does not edit.
   */
  openMenu(id: string, at: Point): boolean {
    const store = this.session.store;
    const { readOnly, canComment } = this.state.get();
    if ((readOnly && !canComment) || !isInteractiveItem(store.item(id))) return false;
    if (!store.selection.includes(id)) store.select([id]);
    this.menu.set({ id, x: at.x, y: at.y });
    return true;
  }

  closeMenu(): void {
    this.menu.set(null);
  }

  /** Puts the link to an item on the clipboard (`itemLink` builds it) and says so. */
  async copyLink(id: string): Promise<void> {
    const link = this.options.itemLink?.(id);
    if (link === undefined) return;
    await this.writeClipboard(link);
    this.options.notify?.('Link copied', link);
  }

  /** Ends text editing; the undo step of the typing ends with it. */
  stopEditing(): void {
    if (this.state.get().editingId === null) return;
    this.patch({ editingId: null });
    this.session.store.gestureEnd();
  }

  // Clipboard -------------------------------------------------------------------------------

  /** The world point of the middle of the canvas. */
  centre(): Point {
    const { size } = this.state.get();
    return screenToWorld(this.session.store.viewport, { x: size.width / 2, y: size.height / 2 });
  }

  /** Where a paste or a drop without a pointer lands: the last pointer position, else the middle. */
  private anchor(): Point {
    return this.pointerWorld ?? this.centre();
  }

  private async writeClipboard(text: string): Promise<void> {
    try {
      if (this.options.writeClipboard) await this.options.writeClipboard(text);
      else await navigator.clipboard.writeText(text);
    } catch {
      // The browser refused (no permission or focus); the copy stays on the board only.
    }
  }

  private async pasteFromClipboard(): Promise<void> {
    try {
      const text = this.options.readClipboard
        ? await this.options.readClipboard()
        : await navigator.clipboard.readText();
      this.pasteText(text);
    } catch {
      // No permission to read the clipboard: the browser's own paste event still works.
    }
  }

  /**
   * Pastes text: a board payload (from Copy or Cut) becomes the copied items, anything else a text
   * item. Both land centred on the pointer, in one transaction, selected.
   */
  pasteText(text: string, at: Point = this.anchor()): void {
    if (this.state.get().readOnly || text.trim() === '') return;
    const store = this.session.store;
    if (isBoardPayload(text)) {
      this.apply(this.session.controller.paste(text, at));
      return;
    }
    const ref = parsePastedRef(text);
    if (ref !== undefined) {
      this.addRefCard(ref, at);
      return;
    }
    // A pasted web link becomes an embed card, and asking for its preview is part of the paste:
    // a deliberate human action (never done for an agent's embed, or while rendering).
    const link = text.trim();
    if (isHttpUrl(link)) {
      this.addEmbed(link, at);
      return;
    }
    const body = isTextWithinLimit(text.length) ? text : text.slice(0, MAX_TEXT_CHARS);
    store.gestureEnd();
    const id = createItem(store, 'text', { x: at.x - 100, y: at.y - 20, text: body });
    store.gestureEnd();
    if (id !== undefined) store.select([id]);
    this.refreshIdle();
  }

  /**
   * Puts a Wrapt card of entity `ref` (such as `T-205`) on the board, centred on `at`, selected;
   * one undo step. A pasted key or link and "Add Wrapt item" both come here.
   */
  addRefCard(ref: string, at: Point = this.anchor()): string | undefined {
    if (this.state.get().readOnly) return undefined;
    const store = this.session.store;
    store.gestureEnd();
    const id = createItem(store, 'ref_card', {
      x: at.x - 140,
      y: at.y - 46,
      w: 280,
      h: 92,
      d: { ref, title: ref },
    });
    store.gestureEnd();
    if (id !== undefined) store.select([id]);
    this.refreshIdle();
    return id;
  }

  /** Uploads an image and puts it on the board at `at`; failures are told to the person. */
  async addImage(file: File, at: Point = this.anchor()): Promise<string | undefined> {
    if (this.state.get().readOnly) return undefined;
    const upload = this.options.upload;
    if (!upload) return undefined;
    try {
      const [uploaded, natural] = await Promise.all([
        upload(file, 'image'),
        (this.options.imageSize ?? browserImageSize)(file).catch(() => FALLBACK_IMAGE),
      ]);
      const size = boardImageSize(natural);
      const store = this.session.store;
      store.gestureEnd();
      const id = createItem(store, 'image', {
        x: at.x - size.width / 2,
        y: at.y - size.height / 2,
        w: size.width,
        h: size.height,
        d: { file: uploaded.id, name: uploaded.name, alt: uploaded.name },
      });
      store.gestureEnd();
      if (id !== undefined) store.select([id]);
      this.refreshIdle();
      return id;
    } catch (error) {
      this.options.notify?.(
        'Could not add the image',
        error instanceof Error ? error.message : 'Try again.',
      );
      return undefined;
    }
  }

  // Tags ------------------------------------------------------------------------------------

  /**
   * Filters the board by tags (an item without any of them is dimmed). A filter shows the find
   * bar, which holds the chips and the Clear button, so a shared `?tag=` link is never hidden.
   */
  setTagFilter(tags: readonly string[]): void {
    const next = normalizeTags(tags);
    const current = this.tagFilter.get();
    if (next.length === current.length && next.every((tag, index) => tag === current[index])) {
      return;
    }
    this.tagFilter.set(next);
    if (next.length > 0 && !this.find.get()) this.find.set(true);
  }

  /** Adds the tag to the filter, or takes it out when it is there. */
  toggleTagFilter(tag: string): void {
    this.setTagFilter(toggleTagIn(this.tagFilter.get(), tag));
  }

  // Tables ----------------------------------------------------------------------------------

  /** Puts a 3 x 3 table (330 x 114, as the mockup) centred on `at`, selected; one undo step. */
  addTable(at: Point = this.anchor()): string | undefined {
    if (this.state.get().readOnly) return undefined;
    const store = this.session.store;
    store.gestureEnd();
    const id = createItem(store, 'table', { x: at.x - 165, y: at.y - 57, w: 330, h: 114 });
    store.gestureEnd();
    if (id !== undefined) store.select([id]);
    this.refreshIdle();
    return id;
  }

  /** Adds or removes the last row or column of a table; the table grows or shrinks with it. */
  changeTable(id: string, op: TableOp): boolean {
    if (this.state.get().readOnly) return false;
    return tableStructure(this.session.store, id, op);
  }

  // Embeds ----------------------------------------------------------------------------------

  private setEmbedStatus(id: string, status: EmbedStatus | undefined): void {
    const next = new Map(this.embedStatus.get());
    if (status === undefined) next.delete(id);
    else next.set(id, status);
    this.embedStatus.set(next);
  }

  /**
   * Puts an embed card for `url` (http or https only) centred on `at`, selected, and asks for its
   * preview once: placing the card is a deliberate human action. The card shows its host until the
   * answer comes, and keeps showing it when the preview is unavailable.
   */
  addEmbed(url: string, at: Point = this.anchor()): string | undefined {
    if (this.state.get().readOnly) return undefined;
    const link = url.trim();
    if (!isHttpUrl(link)) {
      this.options.notify?.('Only http and https links can be embedded');
      return undefined;
    }
    const store = this.session.store;
    store.gestureEnd();
    const id = createItem(store, 'embed', {
      x: at.x - 150,
      y: at.y - 37,
      w: 300,
      h: 74,
      d: { url: link },
    });
    store.gestureEnd();
    if (id === undefined) return undefined;
    store.select([id]);
    this.refreshIdle();
    void this.loadEmbedPreview(id);
    return id;
  }

  /**
   * Asks the server for the preview of an embed's link and stores the answer in the item (one undo
   * step; the card grows to show it). Only deliberate actions call this. A failure leaves the card
   * as it is and tells the person; true when a preview was stored.
   */
  async loadEmbedPreview(id: string): Promise<boolean> {
    const fetchPreview = this.options.linkPreview;
    if (this.state.get().readOnly || fetchPreview === undefined) return false;
    const store = this.session.store;
    const item = store.item(id);
    const url = item?.t === 'embed' ? item.d['url'] : undefined;
    if (item === undefined || item.lock || !isHttpUrl(url)) return false;
    if (this.embedStatus.get().get(id) === 'loading') return false;
    const unavailable = (): false => {
      this.setEmbedStatus(id, 'unavailable');
      this.options.notify?.('Preview unavailable', urlHost(url));
      return false;
    };
    this.setEmbedStatus(id, 'loading');
    try {
      const result = await fetchPreview(url);
      const current = store.item(id);
      // The link was edited or the card deleted while the answer was on its way.
      if (current?.t !== 'embed' || current.d['url'] !== url) {
        this.setEmbedStatus(id, undefined);
        return false;
      }
      if (result.status !== 'loaded') return unavailable();
      store.gestureEnd();
      const stored = store.transact(() => {
        const done = setEmbedPreview(store, id, {
          title: result.title ?? '',
          description: result.description ?? '',
          site: result.site ?? '',
        });
        const [x, y, w, h] = current.g;
        if (done && h < 120 && !current.lock) resizeItem(store, id, { x, y, w, h: 150 });
        return done;
      });
      store.gestureEnd();
      if (!stored) return unavailable();
      this.setEmbedStatus(id, undefined);
      return true;
    } catch {
      return unavailable();
    }
  }

  /** Changes an embed's link (http or https) and clears its old preview; one undo step. */
  editEmbedUrl(id: string, url: string): boolean {
    if (this.state.get().readOnly) return false;
    const link = url.trim();
    if (!isHttpUrl(link)) {
      this.options.notify?.('Only http and https links can be embedded');
      return false;
    }
    const store = this.session.store;
    const item = store.item(id);
    if (item?.t !== 'embed' || item.lock) return false;
    store.gestureEnd();
    const done = store.transact(() => {
      const stored = setEmbedPreview(store, id, {
        url: link,
        title: '',
        description: '',
        site: '',
      });
      const [x, y, w] = item.g;
      if (stored) resizeItem(store, id, { x, y, w, h: 74 });
      return stored;
    });
    store.gestureEnd();
    this.setEmbedStatus(id, undefined);
    return done;
  }

  /** Opens an address in a new tab (without a referrer). */
  openUrl(url: string): void {
    if (this.options.openUrl) this.options.openUrl(url);
    else window.open(url, '_blank', 'noopener,noreferrer');
  }

  /** Opens the link of an embed card in a new tab (http and https only). */
  openEmbedLink(id: string): void {
    const url = this.session.store.item(id)?.d['url'];
    if (isHttpUrl(url)) this.openUrl(url);
  }

  // Files -----------------------------------------------------------------------------------

  /**
   * Uploads a file (purpose `attachment`) and puts a file card for it centred on `at`, selected.
   * Failures are told to the person.
   */
  async addFile(file: File, at: Point = this.anchor()): Promise<string | undefined> {
    if (this.state.get().readOnly) return undefined;
    const upload = this.options.upload;
    if (!upload) return undefined;
    try {
      const uploaded = await upload(file, 'attachment');
      const store = this.session.store;
      store.gestureEnd();
      const id = createItem(store, 'file', {
        x: at.x - 150,
        y: at.y - 36,
        w: 300,
        h: 72,
        d: {
          file: uploaded.id,
          name: uploaded.name,
          size: file.size,
          ...(file.type === '' ? {} : { mime: file.type }),
        },
      });
      store.gestureEnd();
      if (id !== undefined) store.select([id]);
      this.refreshIdle();
      return id;
    } catch (error) {
      this.options.notify?.(
        'Could not add the file',
        error instanceof Error ? error.message : 'Try again.',
      );
      return undefined;
    }
  }

  /**
   * Puts dropped or pasted files on the board: a picture becomes an image, anything else a file
   * card. Each lands a little lower and to the right of the one before.
   */
  addFiles(files: readonly File[], at: Point = this.anchor()): void {
    files.forEach((file, index) => {
      const to = { x: at.x + index * 24, y: at.y + index * 24 };
      if (file.type.startsWith('image/')) void this.addImage(file, to);
      else void this.addFile(file, to);
    });
  }

  private async pick(): Promise<File | undefined> {
    return this.options.pickFile ? this.options.pickFile() : browserPickFile();
  }

  /** The File tool: asks for a file, then puts its card at `at`. */
  async chooseFile(at: Point = this.anchor()): Promise<string | undefined> {
    if (this.state.get().readOnly) return undefined;
    const file = await this.pick();
    return file === undefined ? undefined : this.addFile(file, at);
  }

  /** Replaces the file of a file card with one the person picks (uploaded as an attachment). */
  async replaceFile(id: string): Promise<boolean> {
    const upload = this.options.upload;
    const store = this.session.store;
    if (this.state.get().readOnly || !upload || store.item(id)?.t !== 'file') return false;
    const file = await this.pick();
    if (file === undefined) return false;
    try {
      const uploaded = await upload(file, 'attachment');
      store.gestureEnd();
      const changed = setItemData(store, [id], {
        file: uploaded.id,
        name: uploaded.name,
        size: file.size,
        mime: file.type === '' ? undefined : file.type,
      });
      store.gestureEnd();
      return changed.length > 0;
    } catch (error) {
      this.options.notify?.(
        'Could not replace the file',
        error instanceof Error ? error.message : 'Try again.',
      );
      return false;
    }
  }
}
