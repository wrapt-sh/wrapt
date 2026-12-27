/** The item types of the `harness-board` format v1 (ADR-0101 section 2). */
export const ITEM_TYPES = [
  'sticky',
  'text',
  'shape',
  'card',
  'ref_card',
  'frame',
  'connector',
  'image',
  'file',
  'stroke',
  'embed',
  'table',
] as const;

export type ItemType = (typeof ITEM_TYPES)[number];

/** What the engine and the web need to know about one item kind (one table, one edit per kind). */
export interface ItemKindInfo {
  /** The name people see (menus, tooltips, placeholders). */
  label: string;
  /** Default size in world units of an item placed by a click. */
  w: number;
  h: number;
  /** Whether the selection tool shows resize handles. */
  resizable: boolean;
  /** Whether the item's Y.Map carries a `tx` text fragment. */
  hasText: boolean;
  /** Whether the canvas draws it and lets people select and edit it. */
  interactive: boolean;
}

function kind(
  label: string,
  w: number,
  h: number,
  flags: { hasText?: boolean; resizable?: boolean } = {},
): ItemKindInfo {
  return {
    label,
    w,
    h,
    resizable: flags.resizable ?? true,
    hasText: flags.hasText ?? false,
    interactive: true,
  };
}

/** The registry of every item kind: the single source for sizes, text and interactivity. */
export const ITEM_KIND_INFO: Readonly<Record<ItemType, ItemKindInfo>> = {
  sticky: kind('Sticky note', 150, 150, { hasText: true }),
  text: kind('Text', 200, 40, { hasText: true }),
  shape: kind('Shape', 160, 90, { hasText: true }),
  card: kind('Card', 240, 74, { hasText: true }),
  ref_card: kind('Wrapt card', 240, 74),
  frame: kind('Frame', 360, 280),
  connector: kind('Connector', 0, 0, { resizable: false }),
  image: kind('Image', 240, 160),
  file: kind('File', 240, 74),
  stroke: kind('Pen', 100, 100),
  embed: kind('Embed', 320, 200),
  table: kind('Table', 320, 160),
};

/** Item types whose Y.Map carries a `tx` text fragment. */
export const TEXT_TYPES: readonly ItemType[] = ITEM_TYPES.filter(
  (type) => ITEM_KIND_INFO[type].hasText,
);

/**
 * Geometry as one atomic value: `[x, y, w, h, r, p]` (top-left, size, rotation in degrees, parent
 * frame id or null). With a parent, `x` and `y` are relative to the frame's top-left.
 */
export type Geometry = [x: number, y: number, w: number, h: number, r: number, p: string | null];

export type Side = 'auto' | 't' | 'r' | 'b' | 'l';

/** A connector end attached to an item, on a side at an offset 0..1, with a world-point hint. */
export interface AttachedEndpoint {
  i: string;
  s: Side;
  o: number;
  pt?: [number, number];
}

/** The attachment a deleted item's connector end had (kept beside the captured free point). */
export interface WasAttachment {
  i: string;
  s: Side;
  o: number;
}

/** A connector end at a world point; `was` keeps the attachment captured by a delete. */
export interface FreeEndpoint {
  x: number;
  y: number;
  was?: WasAttachment;
}

export type Endpoint = AttachedEndpoint | FreeEndpoint;

/** Plain-object snapshot of one item (the read model). `c` is null for non-connectors. */
export interface BoardItem {
  id: string;
  t: ItemType;
  g: Geometry;
  z: string;
  lock: boolean;
  s: Record<string, unknown>;
  d: Record<string, unknown>;
  c: Record<string, unknown> | null;
  by: string;
  ts: number;
  up: number;
  pr: string | null;
  /** Plain-text projection of the `tx` fragment ('' when the item has no text). */
  text: string;
}

export function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

export function isItemType(value: unknown): value is ItemType {
  return typeof value === 'string' && (ITEM_TYPES as readonly string[]).includes(value);
}

/** Rotation applies to shapes, stickies, images and text only (PRD-11 BRD-FR-13). */
export function typeCanRotate(type: ItemType): boolean {
  return type === 'shape' || type === 'sticky' || type === 'image' || type === 'text';
}

export function typeHasText(t: ItemType): boolean {
  return ITEM_KIND_INFO[t].hasText;
}

export function isSide(value: unknown): value is Side {
  return value === 'auto' || value === 't' || value === 'r' || value === 'b' || value === 'l';
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** Reads a stored geometry value into a fresh tuple; undefined when it is not well formed. */
export function parseGeometry(value: unknown): Geometry | undefined {
  if (!Array.isArray(value) || value.length < 6) return undefined;
  const raw = value as unknown[];
  const [x, y, w, h, r, p] = raw;
  if (
    !isFiniteNumber(x) ||
    !isFiniteNumber(y) ||
    !isFiniteNumber(w) ||
    !isFiniteNumber(h) ||
    !isFiniteNumber(r)
  ) {
    return undefined;
  }
  if (p !== null && typeof p !== 'string') return undefined;
  return [x, y, w, h, r, p];
}

function parsePoint(value: unknown): [number, number] | undefined {
  if (!Array.isArray(value) || value.length < 2) return undefined;
  const raw = value as unknown[];
  const [x, y] = raw;
  if (!isFiniteNumber(x) || !isFiniteNumber(y)) return undefined;
  return [x, y];
}

function parseWas(value: unknown): WasAttachment | undefined {
  if (!isRecord(value)) return undefined;
  const { i, s, o } = value;
  if (typeof i !== 'string') return undefined;
  return { i, s: isSide(s) ? s : 'auto', o: isFiniteNumber(o) ? o : 0.5 };
}

/** Reads a stored connector endpoint; undefined when it is neither attached nor free. */
export function parseEndpoint(value: unknown): Endpoint | undefined {
  if (!isRecord(value)) return undefined;
  if (typeof value['i'] === 'string') {
    const attached: AttachedEndpoint = {
      i: value['i'],
      s: isSide(value['s']) ? value['s'] : 'auto',
      o: isFiniteNumber(value['o']) ? value['o'] : 0.5,
    };
    const pt = parsePoint(value['pt']);
    if (pt) attached.pt = pt;
    return attached;
  }
  const { x, y } = value;
  if (!isFiniteNumber(x) || !isFiniteNumber(y)) return undefined;
  const free: FreeEndpoint = { x, y };
  const was = parseWas(value['was']);
  if (was) free.was = was;
  return free;
}

export function isAttachedEndpoint(endpoint: Endpoint): endpoint is AttachedEndpoint {
  return 'i' in endpoint;
}
