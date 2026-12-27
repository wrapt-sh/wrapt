import type { Point, Rect } from '../geometry/rect.ts';
import type { Guide, ResizeHandle } from '../snapping/snap.ts';
import type { BoardStore } from '../store/store.ts';

export type ToolName =
  | 'select'
  | 'hand'
  | 'sticky'
  | 'text'
  | 'shape'
  | 'card'
  | 'frame'
  | 'connector'
  | 'comment'
  | 'pen';

/** The tools that create an item by click or drag. */
export type CreateToolName = 'sticky' | 'text' | 'shape' | 'card' | 'frame';

export const CREATE_TOOLS: readonly CreateToolName[] = ['sticky', 'text', 'shape', 'card', 'frame'];

export function isCreateTool(tool: ToolName): tool is CreateToolName {
  return (CREATE_TOOLS as readonly string[]).includes(tool);
}

/** A pointer event in screen and world coordinates; the host converts with the viewport. */
export interface PointerInput {
  type: 'down' | 'move' | 'up' | 'dblclick';
  world: Point;
  screen: Point;
  shift: boolean;
  alt: boolean;
  /** Ctrl or Cmd. */
  meta: boolean;
  button: number;
  /** Event time in ms; informational. */
  time: number;
}

export interface KeyInput {
  type: 'down' | 'up';
  key: string;
  shift: boolean;
  alt: boolean;
  /** Ctrl or Cmd. */
  meta: boolean;
}

export interface WheelInput {
  screen: Point;
  deltaX: number;
  deltaY: number;
  /** Ctrl or Cmd held, or a trackpad pinch (browsers report pinch as ctrl + wheel). */
  meta: boolean;
}

/** A transient shape drawn while a gesture is under way. The document is never touched. */
export interface Ghost {
  /** The item being moved or resized; null for a new item or a duplicate. */
  id: string | null;
  rect: Rect;
  rotation: number;
}

export type HandleKind = ResizeHandle | 'rotate' | 'end-a' | 'end-b';

export interface Handle {
  kind: HandleKind;
  point: Point;
}

export interface ConnectorPreview {
  points: Point[];
  /** The item the end would attach to on release, when the pointer is over one. */
  targetId: string | null;
}

/** The freehand stroke being recorded by the pen (world points, drawn with the pen's style). */
export interface StrokePreview {
  points: Point[];
  color: string;
  width: number;
}

export interface Preview {
  ghosts: Ghost[];
  guides: Guide[];
  marquee: Rect | null;
  connectorPreview: ConnectorPreview | null;
  handles: Handle[];
  /** The stroke the pen is recording; absent for every other tool. */
  stroke?: StrokePreview | null;
}

export type ZoomMode = 'in' | 'out' | 'fit' | 'selection' | 'reset';

export type Effect =
  | { type: 'edit-text'; id: string }
  | { type: 'open-comment'; point: Point; itemId?: string }
  | { type: 'tool-changed'; tool: ToolName }
  | { type: 'zoom'; mode: ZoomMode }
  | { type: 'clipboard-write'; text: string }
  | { type: 'paste-request' }
  | { type: 'toggle-minimap' }
  | { type: 'find' }
  | { type: 'shortcuts' };

export interface ToolOutput {
  preview: Preview | null;
  cursor: string;
  /** True when this event applied a command to the document. */
  committed: boolean;
  effects: Effect[];
}

/** What the controller offers to a tool. */
export interface ToolHost {
  readonly store: BoardStore;
  /** Whether the board's grid snapping is on (`meta.grid`). */
  gridSnap(): boolean;
  /** Asks the controller to switch tools after the current event (for example back to select). */
  requestTool(tool: ToolName): void;
  /** Whether a create or connector tool stays active after one use. */
  readonly toolLocked: boolean;
}

export interface Tool {
  pointer(input: PointerInput): ToolOutput;
  /** True while a gesture (pointer down) is in progress. */
  readonly active: boolean;
  /** Abandons the gesture without writing anything. */
  cancel(): ToolOutput;
  /** The idle output (cursor, handles) without an event. */
  idle(): ToolOutput;
}

export function emptyPreview(): Preview {
  return { ghosts: [], guides: [], marquee: null, connectorPreview: null, handles: [] };
}

export function isEmptyPreview(preview: Preview): boolean {
  return (
    preview.ghosts.length === 0 &&
    preview.guides.length === 0 &&
    preview.marquee === null &&
    preview.connectorPreview === null &&
    preview.handles.length === 0 &&
    (preview.stroke ?? null) === null
  );
}

/** Builds an output; an empty preview becomes null. */
export function makeOutput(
  preview: Preview | null,
  cursor: string,
  committed = false,
  effects: Effect[] = [],
): ToolOutput {
  return {
    preview: preview && !isEmptyPreview(preview) ? preview : null,
    cursor,
    committed,
    effects,
  };
}

/** Screen distance in px below which a press that moves is still a click. */
export const DRAG_THRESHOLD = 3;

export function screenDistance(a: Point, b: Point): number {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

/** The rectangle spanned by two points, with non-negative size. */
export function rectFromPoints(a: Point, b: Point): Rect {
  return {
    x: Math.min(a.x, b.x),
    y: Math.min(a.y, b.y),
    w: Math.abs(a.x - b.x),
    h: Math.abs(a.y - b.y),
  };
}
