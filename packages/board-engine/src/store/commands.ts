import * as Y from 'yjs';
import type { Point } from '../geometry/rect.ts';
import { frameForRect } from '../geometry/frames.ts';
import { simplifyPoints, strokeShapeOf } from '../geometry/stroke.ts';
import { getItems } from '../model/doc.ts';
import { connectorWaypoints } from '../index-spatial/board-index.ts';
import { anchorPoint, deleteItems } from '../model/delete.ts';
import type { DeleteOptions } from '../model/delete.ts';
import { newItemId } from '../model/ids.ts';
import {
  DEFAULT_COL_WIDTH,
  MAX_CELL_CHARS,
  MAX_DESCRIPTION_CHARS,
  MAX_SITE_CHARS,
  MAX_STROKE_POINTS,
  MAX_STROKE_WIDTH,
  MAX_TABLE_DIM,
  MAX_TITLE_CHARS,
  MIN_STROKE_WIDTH,
  charCount,
  clipChars,
  fitWidths,
  isHttpUrl,
  normalizeCells,
  normalizeTags,
  readTags,
  validateItemData,
} from '../model/item-data.ts';
import {
  addItem,
  reparent,
  resolveWorldRect,
  setData,
  setGeometry,
  setLock,
  setPresentationRank,
  setStyle,
  setUpdatedAt,
  setZ,
} from '../model/items.ts';
import { canAddItem, isTextWithinLimit } from '../model/limits.ts';
import {
  compareKeys,
  generateKeyBetween,
  generateNKeysBetween,
  isValidRank,
  rebalanceTies,
} from '../model/rank.ts';
import type { RankedItem } from '../model/rank.ts';
import { setPlainText } from '../model/text.ts';
import type { BoardItem, Geometry, ItemType, Side } from '../model/types.ts';
import {
  ITEM_KIND_INFO,
  isAttachedEndpoint,
  parseEndpoint,
  typeCanRotate,
  typeHasText,
} from '../model/types.ts';
import { fromPortable } from '../portable/from-portable.ts';
import { toPortable } from '../portable/to-portable.ts';
import type { PortableBoard } from '../portable/types.ts';
import type { BoardStore } from './store.ts';

/*
 * Commands: every function below writes in exactly ONE transaction (or in none when there is
 * nothing to do) and never calls `gestureEnd` itself, except `nudge`, `duplicateItems`, the
 * clipboard commands and the data commands of the V1 kinds (table commands, `setTags`,
 * `setEmbedPreview`), which are complete gestures on their own: each is one undo step. Tools call
 * `store.gestureEnd()` after the command that commits a pointer gesture (plan section 3a, M4).
 * Every command that writes style or data refuses a result over the item limits (16,000
 * serialized characters, per-kind keys), see `validateItemData`.
 */

interface KindDefaults {
  w: number;
  h: number;
  s: Record<string, unknown>;
  d: Record<string, unknown>;
}

/** Default style keys per type (the item shapes of the design). */
const DEFAULT_STYLE: Partial<Record<ItemType, () => Record<string, unknown>>> = {
  sticky: () => ({ fill: 'light_yellow' }),
  shape: () => ({ shape: 'rect' }),
  table: () => ({ header: true }),
};

/** Default data per type: a new table is 3 x 3 and empty. */
const DEFAULT_DATA: Partial<Record<ItemType, () => Record<string, unknown>>> = {
  table: () => ({
    cells: [
      ['', '', ''],
      ['', '', ''],
      ['', '', ''],
    ],
  }),
};

/** Default size (from the kind registry), style and data of a new item of `type`. */
function defaultsFor(type: ItemType): KindDefaults {
  const info = ITEM_KIND_INFO[type];
  return {
    w: info.w,
    h: info.h,
    s: DEFAULT_STYLE[type]?.() ?? {},
    d: DEFAULT_DATA[type]?.() ?? {},
  };
}

const MIN_SIZE = 1;

export interface CreateItemSpec {
  /** Top-left corner in world coordinates. */
  x: number;
  y: number;
  w?: number;
  h?: number;
  r?: number;
  /** Style keys merged over the type's defaults. */
  s?: Record<string, unknown>;
  d?: Record<string, unknown>;
  text?: string;
  lock?: boolean;
  /**
   * The parent frame. Undefined (default): the frame under the item's centre, if any; `null`:
   * none; a frame id: that frame. A frame is never placed into a frame.
   */
  frame?: string | null;
}

function touch(store: BoardStore, id: string): void {
  setUpdatedAt(store.doc, id, store.now());
}

function unique(ids: readonly string[]): string[] {
  return Array.from(new Set(ids));
}

function finite(...values: number[]): boolean {
  return values.every((value) => Number.isFinite(value));
}

function maxRank(keys: Iterable<string>): string | null {
  let best: string | null = null;
  for (const key of keys) if (isValidRank(key) && (best === null || key > best)) best = key;
  return best;
}

/** A rank above every current `z`. */
function topRank(store: BoardStore): string {
  return generateKeyBetween(maxRank(store.sortedItems().map((item) => item.z)), null);
}

function freshId(store: BoardStore): string {
  const items = store.items();
  let id = newItemId(store.rng);
  while (items.has(id)) id = newItemId(store.rng);
  return id;
}

/**
 * Creates an item on top of the stack. Returns its id, or undefined when the board is full
 * (25,000 items, 1,000 frames) or the spec is not finite. Connectors use `createConnector`.
 */
export function createItem(
  store: BoardStore,
  type: ItemType,
  spec: CreateItemSpec,
): string | undefined {
  const defaults = defaultsFor(type);
  const w = spec.w ?? defaults.w;
  const h = spec.h ?? defaults.h;
  const r = spec.r ?? 0;
  if (!finite(spec.x, spec.y, w, h, r) || w < 0 || h < 0) return undefined;
  const style = { ...defaults.s, ...spec.s };
  const data = { ...defaults.d, ...spec.d };
  if (validateItemData(type, style, data).length > 0) return undefined;
  if (!canAddItem(store.doc, type).ok) return undefined;
  return store.transact(() => {
    const items = store.items();
    let parent: string | null = null;
    if (type !== 'frame') {
      if (spec.frame === undefined) {
        parent = frameForRect(store.sortedItems(), { x: spec.x, y: spec.y, w, h, r }) ?? null;
      } else if (spec.frame !== null && items.get(spec.frame)?.t === 'frame') {
        parent = spec.frame;
      }
    }
    const frame = parent === null ? undefined : items.get(parent);
    const g: Geometry = [
      frame ? spec.x - frame.g[0] : spec.x,
      frame ? spec.y - frame.g[1] : spec.y,
      w,
      h,
      r,
      parent,
    ];
    const now = store.now();
    return addItem(store.doc, {
      id: freshId(store),
      t: type,
      g,
      z: topRank(store),
      by: store.userId,
      ts: now,
      s: style,
      d: data,
      ...(spec.text === undefined ? {} : { text: spec.text }),
      ...(spec.lock === true ? { lock: true } : {}),
    });
  });
}

// Movement -----------------------------------------------------------------------------------

function shiftedPoint(value: unknown, dx: number, dy: number): unknown {
  if (Array.isArray(value) && value.length >= 2) {
    const [x, y] = value as unknown[];
    if (typeof x === 'number' && typeof y === 'number') return [x + dx, y + dy];
  }
  return value;
}

function moveConnector(store: BoardStore, item: BoardItem, dx: number, dy: number): void {
  const cMap = getItems(store.doc).get(item.id)?.get('c');
  if (cMap instanceof Y.Map) {
    for (const key of ['a', 'b'] as const) {
      const end = parseEndpoint(cMap.get(key));
      // Attached ends follow their items; only free ends are the connector's own.
      if (end && !isAttachedEndpoint(end)) {
        cMap.set(key, { ...end, x: end.x + dx, y: end.y + dy });
      }
    }
    const wp: unknown = cMap.get('wp');
    if (Array.isArray(wp)) {
      cMap.set(
        'wp',
        (wp as unknown[]).map((point) => shiftedPoint(point, dx, dy)),
      );
    }
  }
  const [x, y, w, h, r, p] = item.g;
  setGeometry(store.doc, item.id, [x + dx, y + dy, w, h, r, p]);
}

/**
 * Moves items by a world delta. Locked items stay. A child whose frame moves in the same call is
 * not moved again (children are frame-relative, so moving the frame moves them); a child moved
 * alone changes its frame-relative position and keeps its parent (`reparentOnDrop` decides
 * membership afterwards). Connectors move their free ends and waypoints only. Returns the moved
 * ids; with nothing to move there is no transaction.
 */
export function moveItems(
  store: BoardStore,
  ids: readonly string[],
  dx: number,
  dy: number,
): string[] {
  if (!finite(dx, dy) || (dx === 0 && dy === 0)) return [];
  const items = store.items();
  const movable = unique(ids).filter((id) => {
    const item = items.get(id);
    return item !== undefined && !item.lock;
  });
  const movableSet = new Set(movable);
  const targets = movable.filter((id) => {
    const parent = items.get(id)?.g[5] ?? null;
    return parent === null || !movableSet.has(parent);
  });
  if (targets.length === 0) return [];
  store.transact(() => {
    for (const id of targets) {
      const item = items.get(id);
      if (!item) continue;
      if (item.t === 'connector') {
        moveConnector(store, item, dx, dy);
      } else {
        const [x, y, w, h, r, p] = item.g;
        setGeometry(store.doc, id, [x + dx, y + dy, w, h, r, p]);
      }
      touch(store, id);
    }
  });
  return targets;
}

/** A keyboard nudge: `moveItems` as a complete gesture (one undo step per key press). */
export function nudge(store: BoardStore, ids: readonly string[], dx: number, dy: number): string[] {
  store.gestureEnd();
  const moved = moveItems(store, ids, dx, dy);
  store.gestureEnd();
  return moved;
}

/**
 * Sets the geometry of one item; `rect` is in the item's own coordinate space (frame-relative for
 * a child). Rotation and parent are kept. Resizing a frame so its corner moves keeps the children
 * where they are in the world. Locked items are refused.
 */
export function resizeItem(
  store: BoardStore,
  id: string,
  rect: { x: number; y: number; w: number; h: number },
): boolean {
  const item = store.item(id);
  if (!item || item.lock || !finite(rect.x, rect.y, rect.w, rect.h)) return false;
  const w = Math.max(MIN_SIZE, rect.w);
  const h = Math.max(MIN_SIZE, rect.h);
  store.transact(() => {
    setGeometry(store.doc, id, [rect.x, rect.y, w, h, item.g[4], item.g[5]]);
    if (item.t === 'frame') {
      const shiftX = rect.x - item.g[0];
      const shiftY = rect.y - item.g[1];
      if (shiftX !== 0 || shiftY !== 0) {
        for (const child of store.sortedItems()) {
          if (child.g[5] !== id) continue;
          const [x, y, cw, ch, cr] = child.g;
          setGeometry(store.doc, child.id, [x - shiftX, y - shiftY, cw, ch, cr, id]);
        }
      }
    }
    touch(store, id);
  });
  return true;
}

/**
 * Sets the rotation in degrees (normalised to 0..360). Locked items are refused, and so are kinds
 * that do not rotate (cards, frames, connectors and the rest), except that any kind can be reset
 * to 0 so an item that arrived rotated can be straightened.
 */
export function rotateItem(store: BoardStore, id: string, degrees: number): boolean {
  const item = store.item(id);
  if (!item || item.lock || !Number.isFinite(degrees)) return false;
  const r = ((degrees % 360) + 360) % 360;
  if (r !== 0 && !typeCanRotate(item.t)) return false;
  const [x, y, w, h, , p] = item.g;
  store.transact(() => {
    setGeometry(store.doc, id, [x, y, w, h, r, p]);
    touch(store, id);
  });
  return true;
}

// Style, data, text, lock ---------------------------------------------------------------------

function mergeKeys(
  base: Record<string, unknown>,
  patch: Record<string, unknown> | undefined,
): Record<string, unknown> {
  const merged = { ...base };
  for (const [key, value] of Object.entries(patch ?? {})) {
    if (value === undefined) Reflect.deleteProperty(merged, key);
    else merged[key] = value;
  }
  return merged;
}

// Whether the item exists and its style and data stay within the limits after the patches.
function acceptsPatch(
  store: BoardStore,
  id: string,
  styleCall: Record<string, unknown> | undefined,
  dataPatch: Record<string, unknown> | undefined,
): boolean {
  const item = store.item(id);
  if (!item) return false;
  const style = mergeKeys(item.s, styleCall);
  const data = mergeKeys(item.d, dataPatch);
  return validateItemData(item.t, style, data).length === 0;
}

/**
 * Merges style keys into every item (`undefined` removes a key). Returns the ids changed; an item
 * whose style or data would break the limits is left out.
 */
export function setItemStyle(
  store: BoardStore,
  ids: readonly string[],
  patch: Record<string, unknown>,
): string[] {
  const targets = unique(ids).filter((id) => acceptsPatch(store, id, patch, undefined));
  if (targets.length === 0) return [];
  store.transact(() => {
    for (const id of targets) {
      setStyle(store.doc, id, patch);
      touch(store, id);
    }
  });
  return targets;
}

/** Merges type-data keys into every item (`undefined` removes a key). */
export function setItemData(
  store: BoardStore,
  ids: readonly string[],
  patch: Record<string, unknown>,
): string[] {
  const targets = unique(ids).filter((id) => acceptsPatch(store, id, undefined, patch));
  if (targets.length === 0) return [];
  store.transact(() => {
    for (const id of targets) {
      setData(store.doc, id, patch);
      touch(store, id);
    }
  });
  return targets;
}

/**
 * Sets the plain text of an item that carries text, as a minimal edit (typing within the undo
 * capture window merges into one step). False for other types, a missing item or a text over the
 * limit.
 */
export function setItemText(store: BoardStore, id: string, text: string): boolean {
  const item = store.item(id);
  if (!item || !typeHasText(item.t) || !isTextWithinLimit(text.length)) return false;
  const itemMap = getItems(store.doc).get(id);
  if (!itemMap) return false;
  store.transact(() => {
    const existing = itemMap.get('tx');
    const tx = existing instanceof Y.XmlFragment ? existing : new Y.XmlFragment();
    if (tx !== existing) itemMap.set('tx', tx);
    setPlainText(tx, text);
    touch(store, id);
  });
  return true;
}

export function lockItems(store: BoardStore, ids: readonly string[], lock = true): string[] {
  const targets = unique(ids).filter((id) => store.items().has(id));
  if (targets.length === 0) return [];
  store.transact(() => {
    for (const id of targets) {
      setLock(store.doc, id, lock);
      touch(store, id);
    }
  });
  return targets;
}

// Stacking order -----------------------------------------------------------------------------

export type ReorderOp = 'front' | 'back' | 'forward' | 'backward';

function listForReorder(
  store: BoardStore,
  field: 'z' | 'pr',
  moving: ReadonlySet<string>,
): RankedItem[] {
  const items = store.sortedItems();
  if (field === 'pr') {
    return items
      .filter((item) => item.t === 'frame' && item.pr !== null)
      .map((item) => ({ id: item.id, z: item.pr ?? '' }))
      .sort((a, b) => compareKeys(a.z, b.z) || compareKeys(a.id, b.id));
  }
  // Frames paint below everything else, so stacking among non-frames (or among frames) ignores
  // the other class; a mixed selection uses the whole stack. Ranks stay global either way.
  const movingItems = items.filter((item) => moving.has(item.id));
  const allFrames = movingItems.length > 0 && movingItems.every((item) => item.t === 'frame');
  const noFrames = movingItems.every((item) => item.t !== 'frame');
  return items
    .filter((item) => (allFrames ? item.t === 'frame' : noFrames ? item.t !== 'frame' : true))
    .map((item) => ({ id: item.id, z: item.z }));
}

function writeRank(store: BoardStore, field: 'z' | 'pr', id: string, key: string): void {
  if (field === 'z') setZ(store.doc, id, key);
  else setPresentationRank(store.doc, id, key);
  touch(store, id);
}

// Moves the block of `ids` in the ordered list. The whole plan is computed first: every rank of a
// run tied with a neighbour becomes distinct (`rebalanceTies`) and the block gets its new keys;
// only then is anything written, in one transaction.
function reorder(
  store: BoardStore,
  ids: readonly string[],
  op: ReorderOp,
  field: 'z' | 'pr',
): boolean {
  const wanted = new Set(ids);
  const initial = listForReorder(store, field, wanted);
  if (!initial.some((entry) => wanted.has(entry.id))) return false;
  const plan = new Map(rebalanceTies(initial));
  const list = initial.map((entry) => ({ id: entry.id, z: plan.get(entry.id) ?? entry.z }));
  const block = list.filter((entry) => wanted.has(entry.id));
  const first = list.findIndex((entry) => wanted.has(entry.id));
  const last = list.length - 1 - [...list].reverse().findIndex((entry) => wanted.has(entry.id));
  const outside = (index: number): RankedItem | undefined => {
    const entry = list[index];
    return entry && !wanted.has(entry.id) ? entry : undefined;
  };
  // undefined: the block is already in place, only the tie repairs (if any) are written.
  let bounds: { lower: string | null; upper: string | null } | undefined;
  if (op === 'front') {
    const tail = list.slice(list.length - block.length);
    if (!tail.every((entry) => wanted.has(entry.id))) {
      bounds = {
        lower: list.filter((entry) => !wanted.has(entry.id)).at(-1)?.z ?? null,
        upper: null,
      };
    }
  } else if (op === 'back') {
    const head = list.slice(0, block.length);
    if (!head.every((entry) => wanted.has(entry.id))) {
      bounds = { lower: null, upper: list.find((entry) => !wanted.has(entry.id))?.z ?? null };
    }
  } else if (op === 'forward') {
    let next = last + 1;
    while (next < list.length && !outside(next)) next += 1;
    if (next < list.length) {
      let after = next + 1;
      while (after < list.length && !outside(after)) after += 1;
      bounds = { lower: list[next]?.z ?? null, upper: list[after]?.z ?? null };
    }
  } else {
    let prev = first - 1;
    while (prev >= 0 && !outside(prev)) prev -= 1;
    if (prev >= 0) {
      let before = prev - 1;
      while (before >= 0 && !outside(before)) before -= 1;
      bounds = {
        lower: before >= 0 ? (list[before]?.z ?? null) : null,
        upper: list[prev]?.z ?? null,
      };
    }
  }
  if (bounds) {
    const keys = generateNKeysBetween(bounds.lower, bounds.upper, block.length);
    block.forEach((entry, position) => {
      const key = keys[position];
      if (key !== undefined) plan.set(entry.id, key);
    });
  }
  if (plan.size === 0) return false;
  return store.transact(() => {
    for (const [id, key] of plan) writeRank(store, field, id, key);
    return true;
  });
}

export function bringToFront(store: BoardStore, ids: readonly string[]): boolean {
  return reorder(store, ids, 'front', 'z');
}

export function sendToBack(store: BoardStore, ids: readonly string[]): boolean {
  return reorder(store, ids, 'back', 'z');
}

export function bringForward(store: BoardStore, ids: readonly string[]): boolean {
  return reorder(store, ids, 'forward', 'z');
}

export function sendBackward(store: BoardStore, ids: readonly string[]): boolean {
  return reorder(store, ids, 'backward', 'z');
}

/**
 * Adds a frame to the presentation (`pr` after the last presented frame) or removes it (`pr`
 * deleted). Returns false for a missing id, a non-frame, or when nothing changes.
 */
export function setFramePresentation(
  store: BoardStore,
  frameId: string,
  presented: boolean,
): boolean {
  const frame = store.item(frameId);
  if (frame?.t !== 'frame') return false;
  if (presented === (frame.pr !== null)) return false;
  store.transact(() => {
    if (presented) {
      const key = generateKeyBetween(
        maxRank(store.sortedItems().flatMap((item) => (item.pr === null ? [] : [item.pr]))),
        null,
      );
      writeRank(store, 'pr', frameId, key);
    } else {
      setPresentationRank(store.doc, frameId, null);
      touch(store, frameId);
    }
  });
  return true;
}

/** Reorders presented frames in the presentation (`pr`); frames outside it are ignored. */
export function reorderPresentation(
  store: BoardStore,
  frameIds: readonly string[],
  op: ReorderOp,
): boolean {
  return reorder(store, frameIds, op, 'pr');
}

// Frames -------------------------------------------------------------------------------------

/**
 * Sets the frame of an item by its centre after a drop (the frame under the centre, or none),
 * keeping its world position. Frames and connectors never get a parent; locked items are left.
 * Returns true when membership changed.
 */
export function reparentOnDrop(store: BoardStore, id: string): boolean {
  const item = store.item(id);
  if (!item || item.t === 'frame' || item.t === 'connector' || item.lock) return false;
  const world = resolveWorldRect(store.items(), id);
  if (!world) return false;
  const frame = frameForRect(store.sortedItems(), world, id) ?? null;
  if (frame === item.g[5]) return false;
  return store.transact(() => {
    const changed = reparent(store.doc, id, frame);
    if (changed) touch(store, id);
    return changed;
  });
}

// Deleting and duplicating ---------------------------------------------------------------------

/**
 * Deletes items in one transaction (connector ends captured, see `deleteItems`). Locked items
 * stay. Returns the removed ids.
 */
export function removeItems(
  store: BoardStore,
  ids: readonly string[],
  opts: DeleteOptions,
): string[] {
  const items = store.items();
  const targets = unique(ids).filter((id) => items.get(id)?.lock === false);
  if (targets.length === 0) return [];
  return store.transact(() => deleteItems(store.doc, targets, opts));
}

/** Deletes the selection (children of a deleted frame go with it unless `keep`). */
export function deleteSelection(
  store: BoardStore,
  opts: DeleteOptions = { frameChildren: 'delete' },
): string[] {
  return removeItems(store, store.selection, opts);
}

/**
 * Inserts portable board JSON as a paste (new ids, references rewritten, ranks after the
 * board's last) in one transaction. Throws a `PortableError` and writes nothing for a payload
 * that is not acceptable.
 */
export function insertPortable(store: BoardStore, json: unknown, offset: Point): string[] {
  return store.transact(
    () =>
      fromPortable(store.doc, json, {
        mode: 'paste',
        now: store.now(),
        by: store.userId,
        offset,
        ...(store.rng ? { rng: store.rng } : {}),
      }).ids,
  );
}

export function selectionPayload(store: BoardStore, ids: readonly string[]): PortableBoard {
  return toPortable(store.doc, { ids, mode: 'paste-source' });
}

/**
 * Copies items next to themselves (default offset 20, 20) through the clipboard closure rules
 * (a frame brings its children). Selects the copies and returns their ids.
 */
export function duplicateItems(
  store: BoardStore,
  ids: readonly string[],
  offset: Point = { x: 20, y: 20 },
): string[] {
  const known = unique(ids).filter((id) => store.items().has(id));
  if (known.length === 0) return [];
  store.gestureEnd();
  const created = insertPortable(store, selectionPayload(store, known), offset);
  store.select(created);
  store.gestureEnd();
  return created;
}

// Connectors ---------------------------------------------------------------------------------

/** What a caller gives for a connector end: attach to an item, or a free world point. */
export type ConnectorEnd = { i: string; s?: Side; o?: number } | { x: number; y: number };

export type ConnectorShape = 'straight' | 'elbow' | 'curved';

function endCentre(store: BoardStore, end: ConnectorEnd): Point | undefined {
  if ('i' in end) {
    const rect = resolveWorldRect(store.items(), end.i);
    return rect ? { x: rect.x + rect.w / 2, y: rect.y + rect.h / 2 } : undefined;
  }
  return { x: end.x, y: end.y };
}

// The stored endpoint (with its `pt` hint for an attached end), or undefined for a missing item.
function storedEnd(
  store: BoardStore,
  end: ConnectorEnd,
  other: ConnectorEnd,
): { value: Record<string, unknown>; point: Point } | undefined {
  if (!('i' in end)) return { value: { x: end.x, y: end.y }, point: { x: end.x, y: end.y } };
  const rect = resolveWorldRect(store.items(), end.i);
  if (!rect) return undefined;
  const side = end.s ?? 'auto';
  const offset = end.o ?? 0.5;
  const point = anchorPoint(rect, side, offset, endCentre(store, other));
  return { value: { i: end.i, s: side, o: offset, pt: [point.x, point.y] }, point };
}

function pointsGeometry(a: Point, b: Point): Geometry {
  return [
    Math.min(a.x, b.x),
    Math.min(a.y, b.y),
    Math.abs(a.x - b.x),
    Math.abs(a.y - b.y),
    0,
    null,
  ];
}

/**
 * Creates a connector between two ends on top of the stack. Returns undefined when an end names a
 * missing item, a coordinate is not finite, or the board is full. Its `g` is the box around the
 * two end points (a cache; the route is computed from the ends on every render).
 */
export function createConnector(
  store: BoardStore,
  from: ConnectorEnd,
  to: ConnectorEnd,
  shape: ConnectorShape = 'elbow',
): string | undefined {
  const a = storedEnd(store, from, to);
  const b = storedEnd(store, to, from);
  if (!a || !b || !canAddItem(store.doc, 'connector').ok) return undefined;
  if (!finite(a.point.x, a.point.y, b.point.x, b.point.y)) return undefined;
  return store.transact(() =>
    addItem(store.doc, {
      id: freshId(store),
      t: 'connector',
      g: pointsGeometry(a.point, b.point),
      z: topRank(store),
      by: store.userId,
      ts: store.now(),
      c: { a: a.value, b: b.value, shape },
    }),
  );
}

function connectorMap(store: BoardStore, id: string): Y.Map<unknown> | undefined {
  const item = store.item(id);
  if (item?.t !== 'connector') return undefined;
  const cMap = getItems(store.doc).get(id)?.get('c');
  return cMap instanceof Y.Map ? (cMap as Y.Map<unknown>) : undefined;
}

export function setConnectorShape(store: BoardStore, id: string, shape: ConnectorShape): boolean {
  const cMap = connectorMap(store, id);
  if (!cMap) return false;
  store.transact(() => {
    cMap.set('shape', shape);
    touch(store, id);
  });
  return true;
}

/** Sets arrowheads: `ah` at end a, `bh` at end b (`none`, `arrow`, `dot`, `diamond`). */
export function setConnectorHeads(
  store: BoardStore,
  id: string,
  heads: { ah?: string; bh?: string },
): boolean {
  const cMap = connectorMap(store, id);
  if (!cMap) return false;
  store.transact(() => {
    if (heads.ah !== undefined) cMap.set('ah', heads.ah);
    if (heads.bh !== undefined) cMap.set('bh', heads.bh);
    touch(store, id);
  });
  return true;
}

/** Replaces one or both ends (attach to an item or free point) and refreshes the `pt` hints. */
export function setConnectorEnds(
  store: BoardStore,
  id: string,
  ends: { a?: ConnectorEnd; b?: ConnectorEnd },
): boolean {
  const cMap = connectorMap(store, id);
  const item = store.item(id);
  if (!cMap || !item?.c) return false;
  const current = (key: 'a' | 'b'): ConnectorEnd | undefined => {
    const end = parseEndpoint(item.c?.[key]);
    if (!end) return undefined;
    return isAttachedEndpoint(end) ? { i: end.i, s: end.s, o: end.o } : { x: end.x, y: end.y };
  };
  const from = ends.a ?? current('a');
  const to = ends.b ?? current('b');
  if (!from || !to) return false;
  const a = storedEnd(store, from, to);
  const b = storedEnd(store, to, from);
  if (!a || !b) return false;
  store.transact(() => {
    if (ends.a) cMap.set('a', a.value);
    if (ends.b) cMap.set('b', b.value);
    setGeometry(store.doc, id, pointsGeometry(a.point, b.point));
    touch(store, id);
  });
  return true;
}

/** Sets the waypoints that bend the route; an empty list (or null) removes them. */
export function setConnectorWaypoints(
  store: BoardStore,
  id: string,
  points: readonly Point[] | null,
): boolean {
  const cMap = connectorMap(store, id);
  if (!cMap) return false;
  if (points?.some((point) => !finite(point.x, point.y))) return false;
  store.transact(() => {
    if (points === null || points.length === 0) cMap.delete('wp');
    else
      cMap.set(
        'wp',
        points.map((point) => [point.x, point.y]),
      );
    touch(store, id);
  });
  return true;
}

function waypointsOf(store: BoardStore, id: string): Point[] | undefined {
  const item = store.item(id);
  return item?.t === 'connector' && item.c ? connectorWaypoints(item.c) : undefined;
}

function isIndex(index: number, max: number): boolean {
  return Number.isInteger(index) && index >= 0 && index <= max;
}

/**
 * Inserts a waypoint at `index` (0 = first after the start, `length` = last); one undo step.
 * False for a bad index, a non-finite point or a non-connector.
 */
export function addWaypoint(store: BoardStore, id: string, index: number, point: Point): boolean {
  const current = waypointsOf(store, id);
  if (!current || !isIndex(index, current.length)) return false;
  return setConnectorWaypoints(store, id, current.toSpliced(index, 0, point));
}

/** Moves the waypoint at `index` to `point`; one undo step. */
export function moveWaypoint(store: BoardStore, id: string, index: number, point: Point): boolean {
  const current = waypointsOf(store, id);
  if (!current || !isIndex(index, current.length - 1)) return false;
  return setConnectorWaypoints(store, id, current.with(index, point));
}

/**
 * Removes the waypoint at `index`; one undo step. Removing the last one deletes `c.wp`, which
 * restores the automatic route.
 */
export function removeWaypoint(store: BoardStore, id: string, index: number): boolean {
  const current = waypointsOf(store, id);
  if (!current || !isIndex(index, current.length - 1)) return false;
  return setConnectorWaypoints(store, id, current.toSpliced(index, 1));
}

/**
 * Sets the connector label (plain text) in its `c.lb` text fragment, creating the fragment when
 * there is none; an empty label removes it. A legacy scalar `c.label` is dropped on the way.
 */
export function setConnectorLabel(store: BoardStore, id: string, label: string): boolean {
  const cMap = connectorMap(store, id);
  if (!cMap || !isTextWithinLimit(label.length)) return false;
  store.transact(() => {
    cMap.delete('label');
    if (label === '') {
      cMap.delete('lb');
    } else {
      const existing: unknown = cMap.get('lb');
      let fragment: Y.XmlFragment;
      if (existing instanceof Y.XmlFragment) {
        fragment = existing;
      } else {
        fragment = new Y.XmlFragment();
        cMap.set('lb', fragment);
      }
      setPlainText(fragment, label);
    }
    touch(store, id);
  });
  return true;
}

// Converting to a Wrapt card -----------------------------------------------------------------

/**
 * Turns a sticky or card into a `ref_card` of entity `ref` (a key such as `T-205`) in ONE
 * transaction, so one undo restores the sticky with its text and style (BD4 T8, plan G3):
 *
 *   convertToRefCard(store: BoardStore, id: string, ref: string, title: string): boolean
 *
 * The id, geometry (and so the frame and the position), lock, rank and `by` are kept. The text
 * fragment `tx` and the style are removed (a `ref_card` carries none); `d` is replaced by
 * `{ ref, title }`, where `title` is only the cached face of the entity. Connectors attached to
 * the item stay attached because the id is unchanged. Returns false for a missing item, a type
 * other than sticky or card, a locked item or an empty `ref`.
 */
export function convertToRefCard(
  store: BoardStore,
  id: string,
  ref: string,
  title: string,
): boolean {
  const item = store.item(id);
  if (!item || (item.t !== 'sticky' && item.t !== 'card') || item.lock || ref === '') return false;
  const itemMap = getItems(store.doc).get(id);
  if (!itemMap) return false;
  store.transact(() => {
    itemMap.set('t', 'ref_card');
    itemMap.delete('tx');
    const style = itemMap.get('s');
    if (style instanceof Y.Map) for (const key of Array.from(style.keys())) style.delete(key);
    const data = itemMap.get('d');
    if (data instanceof Y.Map) {
      for (const key of Array.from(data.keys())) data.delete(key);
      data.set('ref', ref);
      data.set('title', title);
    } else {
      const fresh = new Y.Map<unknown>();
      fresh.set('ref', ref);
      fresh.set('title', title);
      itemMap.set('d', fresh);
    }
    touch(store, id);
  });
  return true;
}

// Strokes --------------------------------------------------------------------------------------

export interface CreateStrokeSpec {
  /** The recorded points in world coordinates (at most 1000; use `fitStrokePoints` first). */
  points: readonly Point[];
  /** A colour token or literal; `ink` by default. */
  color?: string;
  /** Line width in world units, clamped to 1..24; 3 by default. */
  width?: number;
  frame?: string | null;
}

/** Points closer than this (world units) to the line between their neighbours are dropped. */
export const STROKE_SIMPLIFY_TOLERANCE = 0.25;

/**
 * Creates a freehand stroke in one transaction: the points are simplified, then stored in the
 * base space of the item's own box (`d.pts` flat, rounded to 0.1, with `d.bw` and `d.bh`), so a
 * later resize writes only `g`. A stroke over a very large area whose numbers would pass the
 * 16,000 character item limit is simplified harder until it fits. Returns undefined for no
 * points, more than 1000 points or a point that is not finite.
 */
export function createStroke(store: BoardStore, spec: CreateStrokeSpec): string | undefined {
  if (spec.points.length === 0 || spec.points.length > MAX_STROKE_POINTS) return undefined;
  const width = Math.min(MAX_STROKE_WIDTH, Math.max(MIN_STROKE_WIDTH, spec.width ?? 3));
  const style = { color: spec.color ?? 'ink', width };
  let tolerance = STROKE_SIMPLIFY_TOLERANCE;
  for (let attempt = 0; attempt < 12; attempt += 1) {
    const shape = strokeShapeOf(simplifyPoints(spec.points, tolerance));
    if (!shape) return undefined;
    const data = { pts: shape.pts, bw: shape.bw, bh: shape.bh };
    if (validateItemData('stroke', style, data).length === 0) {
      return createItem(store, 'stroke', {
        x: shape.box.x,
        y: shape.box.y,
        w: shape.box.w,
        h: shape.box.h,
        s: style,
        d: data,
        ...(spec.frame === undefined ? {} : { frame: spec.frame }),
      });
    }
    tolerance *= 4;
  }
  return undefined;
}

// Tables ---------------------------------------------------------------------------------------

function tableOf(
  store: BoardStore,
  id: string,
): { item: BoardItem; cells: string[][] } | undefined {
  const item = store.item(id);
  if (item?.t !== 'table' || item.lock) return undefined;
  return { item, cells: normalizeCells(item.d['cells']) };
}

// Writes the whole cells value (and optionally the widths) as one undo step; false when the
// result would break a table or item limit.
function writeTable(
  store: BoardStore,
  item: BoardItem,
  cells: string[][],
  widths?: number[] | null,
): boolean {
  const patch: Record<string, unknown> = { cells };
  if (widths !== undefined) patch['widths'] = widths === null ? undefined : widths;
  if (validateItemData('table', item.s, mergeKeys(item.d, patch)).length > 0) return false;
  store.gestureEnd();
  store.transact(() => {
    setData(store.doc, item.id, patch);
    touch(store, item.id);
  });
  store.gestureEnd();
  return true;
}

function inRange(index: number, size: number): boolean {
  return Number.isInteger(index) && index >= 0 && index < size;
}

function currentWidths(item: BoardItem, cols: number): number[] | undefined {
  return Array.isArray(item.d['widths'])
    ? fitWidths(item.d['widths'], cols, DEFAULT_COL_WIDTH)
    : undefined;
}

/** Sets one cell (at most 500 characters, 8000 in all). Row and column must exist. */
export function setCell(
  store: BoardStore,
  id: string,
  row: number,
  col: number,
  text: string,
): boolean {
  const table = tableOf(store, id);
  if (!table || charCount(text) > MAX_CELL_CHARS) return false;
  const first = table.cells[0];
  if (!first || !inRange(row, table.cells.length) || !inRange(col, first.length)) return false;
  const cells = table.cells.map((line) => [...line]);
  const target = cells[row];
  if (!target || target[col] === text) return false;
  target[col] = text;
  return writeTable(store, table.item, cells);
}

/** Inserts an empty row before index `at` (the end by default). At most 20 rows. */
export function addRow(store: BoardStore, id: string, at?: number): boolean {
  const table = tableOf(store, id);
  const first = table?.cells[0];
  if (!table || !first || table.cells.length >= MAX_TABLE_DIM) return false;
  const index = Math.min(table.cells.length, Math.max(0, Math.trunc(at ?? table.cells.length)));
  const cells = table.cells.map((row) => [...row]);
  cells.splice(
    index,
    0,
    first.map(() => ''),
  );
  return writeTable(store, table.item, cells);
}

/** Inserts an empty column before index `at` (the end by default). At most 20 columns. */
export function addCol(store: BoardStore, id: string, at?: number): boolean {
  const table = tableOf(store, id);
  const first = table?.cells[0];
  if (!table || !first || first.length >= MAX_TABLE_DIM) return false;
  const index = Math.min(first.length, Math.max(0, Math.trunc(at ?? first.length)));
  const cells = table.cells.map((row) => {
    const copy = [...row];
    copy.splice(index, 0, '');
    return copy;
  });
  const widths = currentWidths(table.item, first.length);
  if (widths) {
    const mean = widths.reduce((sum, w) => sum + w, 0) / Math.max(1, widths.length);
    widths.splice(index, 0, Math.round(mean));
  }
  return writeTable(store, table.item, cells, widths);
}

/** Removes a row. The last row stays (a table always has one row and one column). */
export function removeRow(store: BoardStore, id: string, at: number): boolean {
  const table = tableOf(store, id);
  if (!table || table.cells.length <= 1 || !inRange(at, table.cells.length)) return false;
  const cells = table.cells.filter((_, index) => index !== at);
  return writeTable(store, table.item, cells);
}

/** Removes a column. The last column stays. */
export function removeCol(store: BoardStore, id: string, at: number): boolean {
  const table = tableOf(store, id);
  const first = table?.cells[0];
  if (!table || !first || first.length <= 1 || !inRange(at, first.length)) return false;
  const cells = table.cells.map((row) => row.filter((_, index) => index !== at));
  const widths = currentWidths(table.item, first.length)?.filter((_, index) => index !== at);
  return writeTable(store, table.item, cells, widths);
}

/**
 * Sets the column widths (each clamped to 24..2000 world units), padded or cut to the column
 * count. False for a missing table, a width that is not finite or no change.
 */
export function setWidths(store: BoardStore, id: string, widths: readonly number[]): boolean {
  const table = tableOf(store, id);
  const first = table?.cells[0];
  if (!table || !first || !widths.every((w) => Number.isFinite(w))) return false;
  const next = fitWidths(widths, first.length, DEFAULT_COL_WIDTH);
  const before = currentWidths(table.item, first.length);
  if (before && before.length === next.length && before.every((w, i) => w === next[i])) {
    return false;
  }
  return writeTable(store, table.item, table.cells, next);
}

// Tags and embed previews ----------------------------------------------------------------------

/**
 * Sets the tags of items as one undo step: trimmed, deduplicated (ignoring case), each cut to 24
 * characters, at most 10 kept; an empty list removes `d.tags`. Returns the ids changed.
 */
export function setTags(
  store: BoardStore,
  ids: readonly string[],
  tags: readonly string[],
): string[] {
  const clean = normalizeTags(tags);
  const patch: Record<string, unknown> = { tags: clean.length === 0 ? undefined : clean };
  const targets = unique(ids).filter((id) => {
    const item = store.item(id);
    if (!item) return false;
    if (JSON.stringify(readTags(item.d)) === JSON.stringify(clean)) return false;
    return validateItemData(item.t, item.s, mergeKeys(item.d, patch)).length === 0;
  });
  if (targets.length === 0) return [];
  store.gestureEnd();
  store.transact(() => {
    for (const id of targets) {
      setData(store.doc, id, patch);
      touch(store, id);
    }
  });
  store.gestureEnd();
  return targets;
}

/** What a link preview gives an embed card (all optional; an empty string removes a field). */
export interface EmbedPreview {
  url?: string;
  title?: string;
  description?: string;
  site?: string;
}

function clip(value: string, limit: number): string | undefined {
  const text = clipChars(value.replace(/\s+/g, ' ').trim(), limit);
  return text === '' ? undefined : text;
}

/**
 * Stores a link preview in an embed's data (`url`, `title`, `description`, `site`, trimmed and cut
 * to their limits) as one undo step. False for a missing or locked item, another type, or a `url`
 * that is not http or https (at most 2000 characters).
 */
export function setEmbedPreview(store: BoardStore, id: string, preview: EmbedPreview): boolean {
  const item = store.item(id);
  if (item?.t !== 'embed' || item.lock) return false;
  const patch: Record<string, unknown> = {};
  if (preview.url !== undefined) {
    if (preview.url !== '' && !isHttpUrl(preview.url)) return false;
    patch['url'] = preview.url === '' ? undefined : preview.url;
  }
  if (preview.title !== undefined) patch['title'] = clip(preview.title, MAX_TITLE_CHARS);
  if (preview.description !== undefined) {
    patch['description'] = clip(preview.description, MAX_DESCRIPTION_CHARS);
  }
  if (preview.site !== undefined) patch['site'] = clip(preview.site, MAX_SITE_CHARS);
  if (Object.keys(patch).length === 0) return false;
  if (validateItemData('embed', item.s, mergeKeys(item.d, patch)).length > 0) return false;
  store.gestureEnd();
  store.transact(() => {
    setData(store.doc, id, patch);
    touch(store, id);
  });
  store.gestureEnd();
  return true;
}
