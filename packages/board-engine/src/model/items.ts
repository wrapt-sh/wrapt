import * as Y from 'yjs';
import { LOCAL_ORIGIN, getItems } from './doc.ts';
import { isValidItemId, newItemId } from './ids.ts';
import { compareRank } from './rank.ts';
import { getPlainText, setPlainText } from './text.ts';
import type { BoardItem, Geometry, ItemType } from './types.ts';
import { isItemType, isRecord, parseGeometry, typeHasText } from './types.ts';

/** What `addItem` needs to build an item. Timestamps are passed in so tests stay deterministic. */
export interface AddItemSpec {
  id?: string;
  t: ItemType;
  g: Geometry;
  z: string;
  by: string;
  ts: number;
  up?: number;
  lock?: boolean;
  s?: Record<string, unknown>;
  d?: Record<string, unknown>;
  /** Initial plain text, for types that carry a `tx` fragment. */
  text?: string;
  /** Connector data (`a`, `b`, `shape`, `ah`, `bh`, `wrapt`); connectors always get a `c` map. */
  c?: Record<string, unknown>;
  pr?: string | null;
}

/** Anything with a geometry: enough to resolve frame-relative coordinates. */
export interface GeometryHolder {
  readonly g: Geometry;
}

export interface WorldRect {
  x: number;
  y: number;
  w: number;
  h: number;
  r: number;
}

function fillMap(target: Y.Map<unknown>, values: Record<string, unknown> | undefined): void {
  if (!values) return;
  for (const [key, value] of Object.entries(values)) {
    if (value !== undefined) target.set(key, value);
  }
}

/** Creates an item and returns its id. Throws on an invalid or duplicate id. */
export function addItem(doc: Y.Doc, spec: AddItemSpec, origin: unknown = LOCAL_ORIGIN): string {
  const id = spec.id ?? newItemId();
  if (!isValidItemId(id)) throw new Error('Invalid item id: ' + String(id));
  const items = getItems(doc);
  if (items.has(id)) throw new Error(`Duplicate item id: ${id}`);
  doc.transact(() => {
    const item = new Y.Map<unknown>();
    items.set(id, item);
    item.set('t', spec.t);
    item.set('g', [...spec.g]);
    item.set('z', spec.z);
    if (spec.lock === true) item.set('lock', true);
    const style = new Y.Map<unknown>();
    item.set('s', style);
    fillMap(style, spec.s);
    const data = new Y.Map<unknown>();
    item.set('d', data);
    fillMap(data, spec.d);
    if (typeHasText(spec.t)) {
      const tx = new Y.XmlFragment();
      item.set('tx', tx);
      if (spec.text !== undefined && spec.text !== '') setPlainText(tx, spec.text);
    }
    if (spec.t === 'connector' || spec.c !== undefined) {
      const connector = new Y.Map<unknown>();
      item.set('c', connector);
      fillMap(connector, spec.c);
    }
    item.set('by', spec.by);
    item.set('ts', spec.ts);
    item.set('up', spec.up ?? spec.ts);
    if (spec.pr !== undefined && spec.pr !== null) item.set('pr', spec.pr);
  }, origin);
  return id;
}

function mapToRecord(value: unknown): Record<string, unknown> {
  if (value instanceof Y.Map) {
    const json: Record<string, unknown> = value.toJSON();
    return json;
  }
  return isRecord(value) ? { ...value } : {};
}

// A connector's `c` map as a plain record; its label fragment `lb` reads as plain text.
function connectorRecord(value: unknown): Record<string, unknown> {
  const record = mapToRecord(value);
  if (value instanceof Y.Map) {
    const lb: unknown = value.get('lb');
    if (lb instanceof Y.XmlFragment) record['lb'] = getPlainText(lb);
  }
  return record;
}

/** Snapshot of one item's Y.Map; undefined when its type is not a known one. */
export function readItemMap(item: Y.Map<unknown>, id: string): BoardItem | undefined {
  const t = item.get('t');
  if (!isItemType(t)) return undefined;
  const z = item.get('z');
  const tx = item.get('tx');
  const c = item.get('c');
  const by = item.get('by');
  const ts = item.get('ts');
  const up = item.get('up');
  const pr = item.get('pr');
  return {
    id,
    t,
    g: parseGeometry(item.get('g')) ?? [0, 0, 0, 0, 0, null],
    z: typeof z === 'string' ? z : '',
    lock: item.get('lock') === true,
    s: mapToRecord(item.get('s')),
    d: mapToRecord(item.get('d')),
    c: c === undefined ? null : connectorRecord(c),
    by: typeof by === 'string' ? by : '',
    ts: typeof ts === 'number' ? ts : 0,
    up: typeof up === 'number' ? up : typeof ts === 'number' ? ts : 0,
    pr: typeof pr === 'string' ? pr : null,
    text: tx instanceof Y.XmlFragment ? getPlainText(tx) : '',
  };
}

export function readItem(doc: Y.Doc, id: string): BoardItem | undefined {
  const item = getItems(doc).get(id);
  return item ? readItemMap(item, id) : undefined;
}

/** All items with a known type, in `(z, id)` order. */
export function readAllItems(doc: Y.Doc): BoardItem[] {
  const result: BoardItem[] = [];
  getItems(doc).forEach((item, id) => {
    const snapshot = readItemMap(item, id);
    if (snapshot) result.push(snapshot);
  });
  return result.sort(compareRank);
}

export function indexById(items: readonly BoardItem[]): Map<string, BoardItem> {
  return new Map(items.map((item) => [item.id, item]));
}

function withItem(
  doc: Y.Doc,
  id: string,
  origin: unknown,
  apply: (item: Y.Map<unknown>) => void,
): boolean {
  const item = getItems(doc).get(id);
  if (!item) return false;
  doc.transact(() => {
    apply(item);
  }, origin);
  return true;
}

/** Replaces the whole `g` array: one key write, so coordinates and parent never disagree. */
export function setGeometry(
  doc: Y.Doc,
  id: string,
  g: Geometry,
  origin: unknown = LOCAL_ORIGIN,
): boolean {
  return withItem(doc, id, origin, (item) => {
    item.set('g', [...g]);
  });
}

function ensureMap(item: Y.Map<unknown>, key: string): Y.Map<unknown> {
  const existing = item.get(key);
  if (existing instanceof Y.Map) return existing as Y.Map<unknown>;
  const created = new Y.Map<unknown>();
  const previous = mapToRecord(existing);
  item.set(key, created);
  fillMap(created, previous);
  return created;
}

function patchMap(
  doc: Y.Doc,
  id: string,
  key: 's' | 'd',
  patch: Record<string, unknown>,
  origin: unknown,
): boolean {
  return withItem(doc, id, origin, (item) => {
    const target = ensureMap(item, key);
    for (const [name, value] of Object.entries(patch)) {
      if (value === undefined) target.delete(name);
      else target.set(name, value);
    }
  });
}

/** Merges style keys into `s`; a value of `undefined` removes the key; other keys are kept. */
export function setStyle(
  doc: Y.Doc,
  id: string,
  patch: Record<string, unknown>,
  origin: unknown = LOCAL_ORIGIN,
): boolean {
  return patchMap(doc, id, 's', patch, origin);
}

/** Merges type-data keys into `d`; a value of `undefined` removes the key. */
export function setData(
  doc: Y.Doc,
  id: string,
  patch: Record<string, unknown>,
  origin: unknown = LOCAL_ORIGIN,
): boolean {
  return patchMap(doc, id, 'd', patch, origin);
}

export function setZ(doc: Y.Doc, id: string, z: string, origin: unknown = LOCAL_ORIGIN): boolean {
  return withItem(doc, id, origin, (item) => {
    item.set('z', z);
  });
}

export function setLock(
  doc: Y.Doc,
  id: string,
  lock: boolean,
  origin: unknown = LOCAL_ORIGIN,
): boolean {
  return withItem(doc, id, origin, (item) => {
    if (lock) item.set('lock', true);
    else item.delete('lock');
  });
}

/** Sets the frame presentation rank; `null` removes the key (frame not in the presentation). */
export function setPresentationRank(
  doc: Y.Doc,
  id: string,
  pr: string | null,
  origin: unknown = LOCAL_ORIGIN,
): boolean {
  return withItem(doc, id, origin, (item) => {
    if (pr === null) item.delete('pr');
    else item.set('pr', pr);
  });
}

/** Sets the informational last-edit time `up` (ms). */
export function setUpdatedAt(
  doc: Y.Doc,
  id: string,
  up: number,
  origin: unknown = LOCAL_ORIGIN,
): boolean {
  return withItem(doc, id, origin, (item) => {
    item.set('up', up);
  });
}

/** World rect of an item: frame-relative coordinates resolved through the parent frame. */
export function resolveWorldRect(
  items: ReadonlyMap<string, GeometryHolder>,
  id: string,
): WorldRect | undefined {
  const item = items.get(id);
  if (!item) return undefined;
  const [x, y, w, h, r, p] = item.g;
  const parent = p === null ? undefined : items.get(p);
  // A missing parent is repaired by the normalizer; until then the numbers read as world ones.
  if (!parent) return { x, y, w, h, r };
  return { x: parent.g[0] + x, y: parent.g[1] + y, w, h, r };
}

/**
 * Moves an item into a frame or out of every frame (`null`), converting its coordinates so its
 * world position is unchanged. One write of `g`. Returns false when the item or frame is missing,
 * or for a frame placed into a frame (frames never nest).
 */
export function reparent(
  doc: Y.Doc,
  id: string,
  frameId: string | null,
  origin: unknown = LOCAL_ORIGIN,
): boolean {
  const items = indexById(readAllItems(doc));
  const item = items.get(id);
  if (!item) return false;
  let parentX = 0;
  let parentY = 0;
  if (frameId !== null) {
    const frame = items.get(frameId);
    if (frame?.t !== 'frame' || frameId === id || item.t === 'frame') return false;
    parentX = frame.g[0];
    parentY = frame.g[1];
  }
  const world = resolveWorldRect(items, id);
  if (!world) return false;
  return setGeometry(
    doc,
    id,
    [world.x - parentX, world.y - parentY, world.w, world.h, world.r, frameId],
    origin,
  );
}
