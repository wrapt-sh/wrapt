import * as Y from 'yjs';
import { getItems } from '../model/doc.ts';
import { anchorPoint } from '../model/anchor-point.ts';
import { resolveWorldRect } from '../model/items.ts';
import { compareRank } from '../model/rank.ts';
import type { BoardItem } from '../model/types.ts';
import {
  isAttachedEndpoint,
  isItemType,
  isRecord,
  parseEndpoint,
  parseGeometry,
} from '../model/types.ts';
import type { Endpoint } from '../model/types.ts';
import { strokeHit, strokeWidth } from '../geometry/stroke.ts';
import { BoxIndex } from './box-index.ts';
import type { Box } from './box-index.ts';
import {
  containsPoint,
  expandRect,
  pointsBBox,
  rectContainsRect,
  rotatedBBox,
  rotatedRectsIntersect,
} from '../geometry/rect.ts';
import type { Point, Rect } from '../geometry/rect.ts';

export type EntryKind = 'item' | 'connector';

/** One indexed thing: an item (by its rotated bounding box) or a connector (by its route). */
export interface IndexEntry extends Box {
  id: string;
  kind: EntryKind;
}

/** Bounds of a connector's route in world space; null when it has no usable route. */
export type RouteBounds = (
  connector: BoardItem,
  itemsById: ReadonlyMap<string, BoardItem>,
) => Rect | null;

/** Exact hit test of a connector (the router supplies one); the default tests its bounds. */
export type ConnectorHit = (
  connector: BoardItem,
  point: Point,
  tolerance: number,
  itemsById: ReadonlyMap<string, BoardItem>,
) => boolean;

export interface BoardIndexOptions {
  routeBounds?: RouteBounds;
  connectorHit?: ConnectorHit;
}

export interface HitOptions {
  /** Screen-independent slack in world units around items and connectors. */
  tolerance?: number;
  /** Candidates for which this returns false are skipped. */
  filter?: (item: BoardItem) => boolean;
}

export interface RectQueryOptions {
  /** `intersect` (default) or `contain` (marquee modes). */
  mode?: 'intersect' | 'contain';
}

function endpointPoint(
  end: Endpoint | undefined,
  items: ReadonlyMap<string, BoardItem>,
  toward?: Point,
): Point | undefined {
  if (!end) return undefined;
  if (!isAttachedEndpoint(end)) return { x: end.x, y: end.y };
  const rect = resolveWorldRect(items, end.i);
  if (rect) return anchorPoint(rect, end.s, end.o, toward);
  return end.pt ? { x: end.pt[0], y: end.pt[1] } : undefined;
}

function centreOfEndpoint(
  end: Endpoint | undefined,
  items: ReadonlyMap<string, BoardItem>,
): Point | undefined {
  if (!end) return undefined;
  if (!isAttachedEndpoint(end)) return { x: end.x, y: end.y };
  const rect = resolveWorldRect(items, end.i);
  if (rect) return { x: rect.x + rect.w / 2, y: rect.y + rect.h / 2 };
  return end.pt ? { x: end.pt[0], y: end.pt[1] } : undefined;
}

export function connectorWaypoints(c: Record<string, unknown>): Point[] {
  const wp = c['wp'];
  if (!Array.isArray(wp)) return [];
  const points: Point[] = [];
  for (const entry of wp as unknown[]) {
    if (Array.isArray(entry) && entry.length >= 2) {
      const [x, y] = entry as unknown[];
      if (typeof x === 'number' && typeof y === 'number') points.push({ x, y });
    } else if (
      isRecord(entry) &&
      typeof entry['x'] === 'number' &&
      typeof entry['y'] === 'number'
    ) {
      points.push({ x: entry['x'], y: entry['y'] });
    }
  }
  return points;
}

/**
 * The default route bounds: the box around the two resolved ends and the waypoints (the straight
 * line when there are none). The connector router replaces it with the real route.
 */
export function straightRouteBounds(
  connector: BoardItem,
  items: ReadonlyMap<string, BoardItem>,
): Rect | null {
  if (!connector.c) return null;
  const a = parseEndpoint(connector.c['a']);
  const b = parseEndpoint(connector.c['b']);
  const start = endpointPoint(a, items, centreOfEndpoint(b, items));
  const end = endpointPoint(b, items, centreOfEndpoint(a, items));
  if (!start || !end) return null;
  return pointsBBox([start, ...connectorWaypoints(connector.c), end]) ?? null;
}

function json(value: unknown): Record<string, unknown> {
  if (value instanceof Y.Map) {
    const result: Record<string, unknown> = value.toJSON();
    return result;
  }
  return isRecord(value) ? { ...value } : {};
}

// An item snapshot without the text projection (always ''): the index never needs it, and typing
// must not cost a re-read.
function readIndexed(map: Y.Map<unknown>, id: string): BoardItem | undefined {
  const t = map.get('t');
  if (!isItemType(t)) return undefined;
  const z = map.get('z');
  const c = map.get('c');
  const by = map.get('by');
  const ts = map.get('ts');
  const up = map.get('up');
  const pr = map.get('pr');
  return {
    id,
    t,
    g: parseGeometry(map.get('g')) ?? [0, 0, 0, 0, 0, null],
    z: typeof z === 'string' ? z : '',
    lock: map.get('lock') === true,
    s: json(map.get('s')),
    d: json(map.get('d')),
    c: c === undefined ? null : json(c),
    by: typeof by === 'string' ? by : '',
    ts: typeof ts === 'number' ? ts : 0,
    up: typeof up === 'number' ? up : typeof ts === 'number' ? ts : 0,
    pr: typeof pr === 'string' ? pr : null,
    text: '',
  };
}

function connectorTargets(item: BoardItem): Set<string> {
  const targets = new Set<string>();
  if (item.t !== 'connector' || !item.c) return targets;
  for (const key of ['a', 'b']) {
    const end = parseEndpoint(item.c[key]);
    if (!end) continue;
    if (isAttachedEndpoint(end)) targets.add(end.i);
    else if (end.was) targets.add(end.was.i);
  }
  return targets;
}

function entryOfBox(id: string, kind: EntryKind, rect: Rect): IndexEntry {
  return { id, kind, minX: rect.x, minY: rect.y, maxX: rect.x + rect.w, maxY: rect.y + rect.h };
}

function boxToRect(box: Box): Rect {
  return { x: box.minX, y: box.minY, w: box.maxX - box.minX, h: box.maxY - box.minY };
}

/**
 * A spatial index of a board document: items by their world bounding box (frame-relative
 * geometry resolved, rotation applied) and connectors by their route bounds. It builds once from
 * the `items` map and then follows `observeDeep`: adding, moving, resizing, deleting, reparenting.
 * A frame that changes dirties all its children and, through the dependency map from an item to
 * the connectors that attach to it (`c.a.i`, `c.b.i`, `was`), all their connectors, so a route
 * never goes stale. Text edits and style changes cost nothing. Call `dispose` to stop observing.
 */
export class BoardIndex {
  private readonly itemsMap: Y.Map<Y.Map<unknown>>;
  private readonly routeBoundsOf: RouteBounds;
  private readonly connectorHitOf: ConnectorHit | undefined;
  private readonly tree = new BoxIndex<IndexEntry>();
  private readonly cache = new Map<string, BoardItem>();
  private readonly entries = new Map<string, IndexEntry>();
  /** frame id -> ids of its children */
  private readonly children = new Map<string, Set<string>>();
  /** item id -> connectors whose endpoints (or `was`) name it */
  private readonly dependents = new Map<string, Set<string>>();
  /** connector id -> item ids it names (to undo `dependents` on change) */
  private readonly targets = new Map<string, Set<string>>();
  /** ids of the frames whose rotation is not a whole turn */
  private readonly rotatedFrames = new Set<string>();
  private readonly observer: (events: Y.YEvent<Y.AbstractType<unknown>>[]) => void;

  constructor(doc: Y.Doc, options: BoardIndexOptions = {}) {
    this.itemsMap = getItems(doc);
    this.routeBoundsOf = options.routeBounds ?? straightRouteBounds;
    this.connectorHitOf = options.connectorHit;
    this.observer = (events) => {
      this.apply(events);
    };
    this.rebuild();
    this.itemsMap.observeDeep(this.observer);
  }

  get size(): number {
    return this.entries.size;
  }

  /** Stops observing the document and drops everything. */
  dispose(): void {
    this.itemsMap.unobserveDeep(this.observer);
    this.clearAll();
  }

  /** Throws away the index and builds it again from the document. */
  rebuild(): void {
    this.clearAll();
    const snapshots: BoardItem[] = [];
    this.itemsMap.forEach((map, id) => {
      const item = readIndexed(map, id);
      if (item) snapshots.push(item);
    });
    for (const item of snapshots) this.track(item);
    const entries: IndexEntry[] = [];
    for (const item of snapshots) {
      const entry = this.entryFor(item);
      if (entry) {
        this.entries.set(item.id, entry);
        entries.push(entry);
      }
    }
    this.tree.load(entries);
  }

  /** The current snapshot of an item (its `text` is always ''). */
  get(id: string): BoardItem | undefined {
    return this.cache.get(id);
  }

  /** The index entry of an item or connector. */
  entry(id: string): IndexEntry | undefined {
    return this.entries.get(id);
  }

  /** Ids of the connectors that depend on an item. */
  dependentsOf(id: string): string[] {
    return [...(this.dependents.get(id) ?? [])].sort();
  }

  /** Ids of the frames whose rotation is not a multiple of 360 degrees, sorted. */
  rotatedFrameIds(): string[] {
    return [...this.rotatedFrames].sort();
  }

  /** Ids of the children of a frame. */
  childrenOf(frameId: string): string[] {
    return [...(this.children.get(frameId) ?? [])].sort();
  }

  /** The box around everything, or undefined for an empty board. */
  bounds(): Rect | undefined {
    const box = this.tree.bounds();
    return box ? boxToRect(box) : undefined;
  }

  /** The entries whose bounding boxes intersect the rectangle. */
  search(rect: Rect): IndexEntry[] {
    return this.tree.search({
      minX: rect.x,
      minY: rect.y,
      maxX: rect.x + rect.w,
      maxY: rect.y + rect.h,
    });
  }

  /**
   * Ids of items and connectors in a rectangle, in `(z, id)` order. `intersect` tests items by
   * their rotated shape; `contain` by their bounding box.
   */
  idsInRect(rect: Rect, options: RectQueryOptions = {}): string[] {
    const mode = options.mode ?? 'intersect';
    const hits: BoardItem[] = [];
    for (const entry of this.search(rect)) {
      const item = this.cache.get(entry.id);
      if (!item) continue;
      if (mode === 'contain') {
        if (rectContainsRect(rect, boxToRect(entry))) hits.push(item);
      } else if (entry.kind === 'connector') {
        hits.push(item);
      } else {
        const world = resolveWorldRect(this.cache, item.id);
        if (world && rotatedRectsIntersect(world, { ...rect, r: 0 })) hits.push(item);
      }
    }
    return hits.sort(compareRank).map((item) => item.id);
  }

  /** Every item or connector under a point, topmost first (`(z, id)` descending). */
  hitTestAll(point: Point, options: HitOptions = {}): string[] {
    const tolerance = options.tolerance ?? 0;
    const probe: Box = {
      minX: point.x - tolerance,
      minY: point.y - tolerance,
      maxX: point.x + tolerance,
      maxY: point.y + tolerance,
    };
    const hits: BoardItem[] = [];
    for (const entry of this.tree.search(probe)) {
      const item = this.cache.get(entry.id);
      if (!item || (options.filter && !options.filter(item))) continue;
      if (entry.kind === 'connector') {
        const hit = this.connectorHitOf
          ? this.connectorHitOf(item, point, tolerance, this.cache)
          : true;
        if (hit) hits.push(item);
      } else {
        const world = resolveWorldRect(this.cache, item.id);
        if (!world) continue;
        // A stroke is hit only near its line, not anywhere in its box.
        const hit =
          item.t === 'stroke'
            ? strokeHit(item, world, point, tolerance)
            : containsPoint(world, point, tolerance);
        if (hit) hits.push(item);
      }
    }
    return hits.sort((a, b) => compareRank(b, a)).map((item) => item.id);
  }

  /** The topmost item or connector under a point: the highest `(z, id)` candidate. */
  hitTest(point: Point, options: HitOptions = {}): string | undefined {
    return this.hitTestAll(point, options)[0];
  }

  private clearAll(): void {
    this.tree.clear();
    this.cache.clear();
    this.entries.clear();
    this.children.clear();
    this.dependents.clear();
    this.targets.clear();
    this.rotatedFrames.clear();
  }

  private entryFor(item: BoardItem): IndexEntry | undefined {
    if (item.t === 'connector') {
      const bounds = this.routeBoundsOf(item, this.cache);
      return bounds ? entryOfBox(item.id, 'connector', bounds) : undefined;
    }
    const world = resolveWorldRect(this.cache, item.id);
    if (!world) return undefined;
    const box = rotatedBBox(world);
    // The line of a stroke is drawn half its width outside the box.
    return entryOfBox(
      item.id,
      'item',
      item.t === 'stroke' ? expandRect(box, strokeWidth(item.s) / 2) : box,
    );
  }

  // Records the item in the child and dependency maps (after `untrack` of its old snapshot).
  private track(item: BoardItem): void {
    this.cache.set(item.id, item);
    if (item.t === 'frame' && item.g[4] % 360 !== 0) this.rotatedFrames.add(item.id);
    const parent = item.g[5];
    if (parent !== null) {
      const set = this.children.get(parent) ?? new Set<string>();
      set.add(item.id);
      this.children.set(parent, set);
    }
    const names = connectorTargets(item);
    if (names.size > 0) this.targets.set(item.id, names);
    for (const name of names) {
      const set = this.dependents.get(name) ?? new Set<string>();
      set.add(item.id);
      this.dependents.set(name, set);
    }
  }

  private untrack(id: string): void {
    const old = this.cache.get(id);
    if (!old) return;
    const parent = old.g[5];
    if (parent !== null) {
      const set = this.children.get(parent);
      set?.delete(id);
      if (set?.size === 0) this.children.delete(parent);
    }
    for (const name of this.targets.get(id) ?? []) {
      const set = this.dependents.get(name);
      set?.delete(id);
      if (set?.size === 0) this.dependents.delete(name);
    }
    this.targets.delete(id);
    this.rotatedFrames.delete(id);
    this.cache.delete(id);
  }

  private apply(events: readonly Y.YEvent<Y.AbstractType<unknown>>[]): void {
    // `moved`: ids whose geometry, type, parent or connector data may have changed.
    // `touched`: ids whose snapshot must be refreshed (style, data, rank, lock) but not re-indexed.
    const moved = new Set<string>();
    const touched = new Set<string>();
    for (const event of events) {
      if (event.target === this.itemsMap) {
        if (event instanceof Y.YMapEvent)
          for (const key of event.keysChanged) moved.add(key as string);
        continue;
      }
      const [id, sub] = event.path;
      if (typeof id !== 'string' || sub === 'tx') continue;
      if (sub === 's' && this.cache.get(id)?.t === 'stroke') {
        // The line width changes how far a stroke reaches beyond its box.
        moved.add(id);
        continue;
      }
      if (event.path.length === 1 && event instanceof Y.YMapEvent) {
        const keys = event.keysChanged as Set<string>;
        if (keys.has('g') || keys.has('t') || keys.has('c')) moved.add(id);
        else touched.add(id);
      } else if (sub === 'c') {
        moved.add(id);
      } else {
        touched.add(id);
      }
    }
    if (moved.size === 0 && touched.size === 0) return;

    // Refresh the snapshots and the child and dependency maps. The children of a parent that
    // disappears (deleted, or its type became unknown) stay in the child map (as stale ids) until
    // their own snapshots change, so they can be dirtied: their coordinates now read as world ones.
    const removedParentChildren: string[] = [];
    for (const id of [...moved, ...touched]) {
      const old = this.cache.get(id);
      const map = this.itemsMap.get(id);
      const next = map ? readIndexed(map, id) : undefined;
      if (old && !next) removedParentChildren.push(...(this.children.get(id) ?? []));
      this.untrack(id);
      if (next) this.track(next);
    }

    const dirty = new Set<string>(moved);
    for (const id of removedParentChildren) dirty.add(id);
    // A child resolves through any parent present in the snapshot, whatever its type.
    for (const id of [...dirty]) for (const child of this.children.get(id) ?? []) dirty.add(child);
    for (const id of [...dirty])
      for (const connector of this.dependents.get(id) ?? []) dirty.add(connector);

    for (const id of dirty) {
      const old = this.entries.get(id);
      if (old) {
        this.tree.remove(old);
        this.entries.delete(id);
      }
      const item = this.cache.get(id);
      const entry = item ? this.entryFor(item) : undefined;
      if (entry) {
        this.entries.set(id, entry);
        this.tree.insert(entry);
      }
    }
  }
}
