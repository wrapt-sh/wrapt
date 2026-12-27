import type { Point, Rect } from '../geometry/rect.ts';
import { pointsBBox, rotatedBBox } from '../geometry/rect.ts';
import { connectorWaypoints } from '../index-spatial/board-index.ts';
import type { BoardIndexOptions } from '../index-spatial/board-index.ts';
import type { WorldRect } from '../model/items.ts';
import { resolveWorldRect } from '../model/items.ts';
import type { BoardItem, Side } from '../model/types.ts';
import { isAttachedEndpoint, parseEndpoint } from '../model/types.ts';
import { anchorOnRect, autoSides, worldSide } from './anchors.ts';
import type { ConcreteSide } from './anchors.ts';
import {
  curveThrough,
  distanceToPolyline,
  flattenCubics,
  orthogonalize,
  polylineMidpoint,
  route,
} from './route.ts';
import type { Route, RouteShape } from './route.ts';

export interface ResolvedEnd {
  point: Point;
  /** The item the end is attached to (also through `was`), when it exists. */
  itemId: string | undefined;
  /** The (local) side the end sits on; undefined for a free end. */
  side: ConcreteSide | undefined;
}

export interface ResolvedConnector {
  id: string;
  shape: RouteShape;
  route: Route;
  start: ResolvedEnd;
  end: ResolvedEnd;
  /** The polyline of the route (`route.points`). */
  points: Point[];
  labelPoint: Point;
  bbox: Rect;
  /** Whether the route was bent through the waypoints `c.wp`. */
  hasWaypoints: boolean;
}

interface EndSource {
  rect: WorldRect | undefined;
  side: Side;
  offset: number;
  fixed: Point | undefined;
  itemId: string | undefined;
}

const POINT_RECT = (p: Point): WorldRect => ({ x: p.x, y: p.y, w: 0, h: 0, r: 0 });

function shapeOf(c: Record<string, unknown>): RouteShape {
  const shape = c['shape'];
  return shape === 'straight' || shape === 'curved' ? shape : 'elbow';
}

function endSource(raw: unknown, items: ReadonlyMap<string, BoardItem>): EndSource | undefined {
  const end = parseEndpoint(raw);
  if (!end) return undefined;
  if (isAttachedEndpoint(end)) {
    const rect = resolveWorldRect(items, end.i);
    if (rect) return { rect, side: end.s, offset: end.o, fixed: undefined, itemId: end.i };
    return end.pt
      ? {
          rect: undefined,
          side: 'auto',
          offset: 0.5,
          fixed: { x: end.pt[0], y: end.pt[1] },
          itemId: undefined,
        }
      : undefined;
  }
  // A free end whose `was` item exists again counts as attached to it.
  const was = end.was;
  if (was) {
    const rect = resolveWorldRect(items, was.i);
    if (rect) return { rect, side: was.s, offset: was.o, fixed: undefined, itemId: was.i };
  }
  return {
    rect: undefined,
    side: 'auto',
    offset: 0.5,
    fixed: { x: end.x, y: end.y },
    itemId: undefined,
  };
}

function rectOf(source: EndSource): WorldRect {
  return source.rect ?? POINT_RECT(source.fixed ?? { x: 0, y: 0 });
}

/**
 * Resolves a connector item against the current geometry of the items it attaches to (frame
 * relative geometry resolved to world), routes it, and measures it. Undefined when the item is
 * not a connector or an end cannot be placed.
 */
export function resolveConnectorItem(
  connector: BoardItem,
  items: ReadonlyMap<string, BoardItem>,
): ResolvedConnector | undefined {
  if (connector.t !== 'connector' || !connector.c) return undefined;
  const a = endSource(connector.c['a'], items);
  const b = endSource(connector.c['b'], items);
  if (!a || !b) return undefined;
  const ra = rectOf(a);
  const rb = rectOf(b);
  const auto = autoSides(ra, rb);
  const sideA: ConcreteSide = a.side === 'auto' ? auto.a : a.side;
  const sideB: ConcreteSide = b.side === 'auto' ? auto.b : b.side;
  const pointA = a.rect
    ? anchorOnRect(a.rect, sideA, a.side === 'auto' ? 0.5 : a.offset)
    : (a.fixed ?? { x: 0, y: 0 });
  const pointB = b.rect
    ? anchorOnRect(b.rect, sideB, b.side === 'auto' ? 0.5 : b.offset)
    : (b.fixed ?? { x: 0, y: 0 });
  // Free ends have no item side: they face back toward the other end.
  const worldA = a.rect ? worldSide(sideA, ra.r) : 'auto';
  const worldB = b.rect ? worldSide(sideB, rb.r) : 'auto';
  const shape = shapeOf(connector.c);
  const waypoints = connectorWaypoints(connector.c);
  const obstacles: Rect[] = [];
  if (a.rect) obstacles.push(rotatedBBox(a.rect));
  if (b.rect) obstacles.push(rotatedBBox(b.rect));
  let routed: Route;
  if (waypoints.length === 0) {
    routed = route(shape, pointA, worldA, pointB, worldB, obstacles);
  } else {
    const through = [pointA, ...waypoints, pointB];
    if (shape === 'curved') {
      const curves = curveThrough(through);
      routed = { shape, points: flattenCubics(curves), curves };
    } else if (shape === 'elbow') {
      const points = orthogonalize(through, {
        firstVertical: worldA === 't' || worldA === 'b',
        arriveHorizontal: worldB === 'l' || worldB === 'r',
      });
      routed = { shape, points, curves: [] };
    } else {
      routed = { shape, points: through, curves: [] };
    }
  }
  const bbox = pointsBBox(routed.points) ?? { x: pointA.x, y: pointA.y, w: 0, h: 0 };
  return {
    id: connector.id,
    shape,
    route: routed,
    start: { point: pointA, itemId: a.itemId, side: a.rect ? sideA : undefined },
    end: { point: pointB, itemId: b.itemId, side: b.rect ? sideB : undefined },
    points: routed.points,
    labelPoint: polylineMidpoint(routed.points),
    bbox,
    hasWaypoints: waypoints.length > 0,
  };
}

/** Resolves the connector with this id from a map of items. */
export function resolveConnector(
  items: ReadonlyMap<string, BoardItem>,
  connectorId: string,
): ResolvedConnector | undefined {
  const connector = items.get(connectorId);
  return connector ? resolveConnectorItem(connector, items) : undefined;
}

/** The bounds of a connector's route; pass it to `BoardIndex` as `routeBounds`. */
export function connectorBounds(
  connector: BoardItem,
  items: ReadonlyMap<string, BoardItem>,
): Rect | null {
  return resolveConnectorItem(connector, items)?.bbox ?? null;
}

function strokeWidth(connector: BoardItem): number {
  const sw = connector.s['sw'];
  return typeof sw === 'number' && Number.isFinite(sw) ? sw : 2;
}

/** Whether a point is within `tolerance` (plus half the stroke width) of a resolved route. */
export function resolvedConnectorHit(
  resolved: ResolvedConnector,
  point: Point,
  tolerance: number,
  width = 2,
): boolean {
  return distanceToPolyline(resolved.points, point) <= tolerance + width / 2;
}

/** Exact hit test of a connector (distance to its flattened route); pass to `BoardIndex`. */
export function connectorHitTest(
  connector: BoardItem,
  point: Point,
  tolerance: number,
  items: ReadonlyMap<string, BoardItem>,
): boolean {
  const resolved = resolveConnectorItem(connector, items);
  if (!resolved) return false;
  return resolvedConnectorHit(resolved, point, tolerance, strokeWidth(connector));
}

/** `BoardIndex` options wired to the real router (bounds and hit test). */
export function makeBoardIndexOptions(): BoardIndexOptions {
  return { routeBounds: connectorBounds, connectorHit: connectorHitTest };
}
