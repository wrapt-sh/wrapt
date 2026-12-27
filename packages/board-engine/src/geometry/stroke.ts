import { MAX_STROKE_POINTS, MAX_STROKE_WIDTH, MIN_STROKE_WIDTH } from '../model/item-data.ts';
import type { Geometry } from '../model/types.ts';
import { distanceToPolyline } from '../router/route.ts';
import { pointsBBox, toLocalPoint } from './rect.ts';
import type { Point, Rect, RotatedRect } from './rect.ts';

/*
 * Freehand strokes (`t: 'stroke'`). The points live in a fixed base space of size `d.bw` x `d.bh`
 * (the item's size at creation), flat as `[x0, y0, x1, y1, ...]`. The item is drawn scaled by
 * `g.w / bw` and `g.h / bh`, so a resize writes only `g` and a concurrent move and resize can
 * never disagree about the points.
 */

/** The width of a stroke in world units when `s.width` is missing or out of range. */
export const DEFAULT_STROKE_WIDTH = 3;

/** Rounds to 0.1, the precision the points are stored with. */
export function round1(value: number): number {
  return Math.round(value * 10) / 10;
}

function isNum(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** The stroke width of a style, clamped to 1..24. */
export function strokeWidth(style: Record<string, unknown>): number {
  const width = style['width'];
  if (!isNum(width)) return DEFAULT_STROKE_WIDTH;
  return Math.min(MAX_STROKE_WIDTH, Math.max(MIN_STROKE_WIDTH, width));
}

/** The base space of a stroke; the item's own size when `bw` or `bh` is missing or not above 0. */
export function strokeBase(item: { g: Geometry; d: Record<string, unknown> }): {
  bw: number;
  bh: number;
} {
  const { bw, bh } = item.d;
  return {
    bw: isNum(bw) && bw > 0 ? bw : Math.max(1, item.g[2]),
    bh: isNum(bh) && bh > 0 ? bh : Math.max(1, item.g[3]),
  };
}

/** The points of `d.pts` in the base space (a trailing odd number and non-numbers are ignored). */
export function readStrokePoints(d: Record<string, unknown>): Point[] {
  const raw = d['pts'];
  if (!Array.isArray(raw)) return [];
  const list = raw as unknown[];
  const points: Point[] = [];
  const count = Math.min(Math.floor(list.length / 2), MAX_STROKE_POINTS);
  for (let i = 0; i < count; i += 1) {
    const x = list[2 * i];
    const y = list[2 * i + 1];
    if (isNum(x) && isNum(y)) points.push({ x, y });
  }
  return points;
}

/**
 * The points of a stroke in the item's own space (origin at the top-left of the unrotated box),
 * mapped through the geometry: `x * w / bw`, `y * h / bh`.
 */
export function strokeLocalPoints(
  item: { g: Geometry; d: Record<string, unknown> },
  size: { w: number; h: number } = { w: item.g[2], h: item.g[3] },
): Point[] {
  const { bw, bh } = strokeBase(item);
  const kx = size.w / bw;
  const ky = size.h / bh;
  return readStrokePoints(item.d).map((p) => ({ x: p.x * kx, y: p.y * ky }));
}

function segmentDistance(p: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lengthSq = dx * dx + dy * dy;
  if (lengthSq === 0) return Math.hypot(p.x - a.x, p.y - a.y);
  const t = Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / lengthSq));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

/**
 * Whether a world point hits a stroke: its distance to the polyline (the points mapped through the
 * world rectangle, rotation undone) is at most half the line width plus `tolerance`. A point
 * inside the box but away from the line misses.
 */
export function strokeHit(
  item: { g: Geometry; s: Record<string, unknown>; d: Record<string, unknown> },
  world: RotatedRect,
  point: Point,
  tolerance = 0,
): boolean {
  const points = strokeLocalPoints(item, { w: world.w, h: world.h });
  if (points.length === 0) return false;
  const local = toLocalPoint(world, point);
  return distanceToPolyline(points, local) <= strokeWidth(item.s) / 2 + tolerance;
}

/**
 * Douglas-Peucker simplification (iterative, so a long recording cannot overflow the stack): drops
 * every point closer than `tolerance` to the line between the kept neighbours. The first and last
 * point are always kept.
 */
export function simplifyPoints(points: readonly Point[], tolerance: number): Point[] {
  if (points.length <= 2 || tolerance <= 0) return [...points];
  const keep = new Array<boolean>(points.length).fill(false);
  keep[0] = true;
  keep[points.length - 1] = true;
  const stack: [number, number][] = [[0, points.length - 1]];
  for (let range = stack.pop(); range; range = stack.pop()) {
    const [from, to] = range;
    const a = points[from];
    const b = points[to];
    if (!a || !b) continue;
    let far = -1;
    let farDistance = tolerance;
    for (let i = from + 1; i < to; i += 1) {
      const p = points[i];
      if (!p) continue;
      const distance = segmentDistance(p, a, b);
      if (distance > farDistance) {
        far = i;
        farDistance = distance;
      }
    }
    if (far === -1) continue;
    keep[far] = true;
    stack.push([from, far], [far, to]);
  }
  return points.filter((_, index) => keep[index] === true);
}

/** Simplifies with a growing tolerance until at most `max` points remain. */
export function fitStrokePoints(
  points: readonly Point[],
  tolerance = 0.5,
  max = MAX_STROKE_POINTS,
): Point[] {
  let current = simplifyPoints(points, tolerance);
  let step = Math.max(tolerance, 0.5);
  for (let guard = 0; current.length > max && guard < 40; guard += 1) {
    step *= 1.6;
    current = simplifyPoints(points, step);
  }
  // A pathological recording (every point a corner at any tolerance) is thinned evenly.
  if (current.length > max) {
    const stride = Math.ceil(current.length / max);
    const last = current[current.length - 1];
    current = current.filter((_, index) => index % stride === 0);
    if (last && current[current.length - 1] !== last) current.push(last);
    current = current.slice(0, max);
  }
  return current;
}

export interface StrokeShape {
  /** The box in world units, equal to the base space `bw` x `bh`. */
  box: Rect;
  bw: number;
  bh: number;
  /** Flat `[x0, y0, ...]` relative to the box, rounded to 0.1. */
  pts: number[];
}

/** The box, base space and flat points for world points (rounded to 0.1); undefined when empty. */
export function strokeShapeOf(points: readonly Point[]): StrokeShape | undefined {
  const bbox = pointsBBox([...points]);
  if (!bbox || points.some((p) => !isNum(p.x) || !isNum(p.y))) return undefined;
  const bw = Math.max(1, round1(bbox.w));
  const bh = Math.max(1, round1(bbox.h));
  const pts: number[] = [];
  for (const p of points) {
    pts.push(Math.min(bw, round1(p.x - bbox.x)), Math.min(bh, round1(p.y - bbox.y)));
  }
  return { box: { x: bbox.x, y: bbox.y, w: bw, h: bh }, bw, bh, pts };
}
