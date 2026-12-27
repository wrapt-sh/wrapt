import type { Point } from '../model/anchor-point.ts';

export type { Point };

/** An axis-aligned rectangle: top-left corner and size. */
export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** A rectangle rotated by `r` degrees clockwise around its centre (`WorldRect` fits). */
export interface RotatedRect extends Rect {
  r: number;
}

/** The corners of a rotated rectangle: top-left, top-right, bottom-right, bottom-left. */
export type Corners = [Point, Point, Point, Point];

function radians(degrees: number): number {
  return (degrees * Math.PI) / 180;
}

function isUnrotated(r: number): boolean {
  return r % 360 === 0;
}

export function rectCentre(rect: Rect): Point {
  return { x: rect.x + rect.w / 2, y: rect.y + rect.h / 2 };
}

export function rotatePoint(point: Point, centre: Point, degrees: number): Point {
  if (isUnrotated(degrees)) return { x: point.x, y: point.y };
  const angle = radians(degrees);
  const cos = Math.cos(angle);
  const sin = Math.sin(angle);
  const dx = point.x - centre.x;
  const dy = point.y - centre.y;
  return { x: centre.x + dx * cos - dy * sin, y: centre.y + dx * sin + dy * cos };
}

export function rectCorners(rect: RotatedRect): Corners {
  const centre = rectCentre(rect);
  const { x, y, w, h, r } = rect;
  return [
    rotatePoint({ x, y }, centre, r),
    rotatePoint({ x: x + w, y }, centre, r),
    rotatePoint({ x: x + w, y: y + h }, centre, r),
    rotatePoint({ x, y: y + h }, centre, r),
  ];
}

/** The axis-aligned bounding box of a point list; undefined for no points. */
export function pointsBBox(points: readonly Point[]): Rect | undefined {
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const point of points) {
    minX = Math.min(minX, point.x);
    minY = Math.min(minY, point.y);
    maxX = Math.max(maxX, point.x);
    maxY = Math.max(maxY, point.y);
  }
  if (minX === Infinity) return undefined;
  return { x: minX, y: minY, w: maxX - minX, h: maxY - minY };
}

/** The axis-aligned bounding box of a rotated rectangle. */
export function rotatedBBox(rect: RotatedRect): Rect {
  if (isUnrotated(rect.r)) return { x: rect.x, y: rect.y, w: rect.w, h: rect.h };
  return pointsBBox(rectCorners(rect)) ?? { x: rect.x, y: rect.y, w: 0, h: 0 };
}

/** Whether two axis-aligned rectangles overlap; touching edges count. */
export function rectsIntersect(a: Rect, b: Rect): boolean {
  return a.x <= b.x + b.w && b.x <= a.x + a.w && a.y <= b.y + b.h && b.y <= a.y + a.h;
}

/** Whether `inner` lies completely inside `outer` (edges may touch). */
export function rectContainsRect(outer: Rect, inner: Rect): boolean {
  return (
    inner.x >= outer.x &&
    inner.y >= outer.y &&
    inner.x + inner.w <= outer.x + outer.w &&
    inner.y + inner.h <= outer.y + outer.h
  );
}

function projection(corners: Corners, axis: Point): [number, number] {
  let min = Infinity;
  let max = -Infinity;
  for (const corner of corners) {
    const value = corner.x * axis.x + corner.y * axis.y;
    min = Math.min(min, value);
    max = Math.max(max, value);
  }
  return [min, max];
}

/** Whether two rotated rectangles overlap (separating axis test); touching counts. */
export function rotatedRectsIntersect(a: RotatedRect, b: RotatedRect): boolean {
  if (isUnrotated(a.r) && isUnrotated(b.r)) return rectsIntersect(a, b);
  const ca = rectCorners(a);
  const cb = rectCorners(b);
  for (const corners of [ca, cb]) {
    for (let i = 0; i < 2; i += 1) {
      const from = corners[i];
      const to = corners[i + 1];
      if (!from || !to) continue;
      const axis = { x: to.y - from.y, y: from.x - to.x };
      const [minA, maxA] = projection(ca, axis);
      const [minB, maxB] = projection(cb, axis);
      if (maxA < minB || maxB < minA) return false;
    }
  }
  return true;
}

/**
 * A world point in the item's own coordinates: origin at the top-left of the unrotated rectangle,
 * x along its width, y along its height. Inside the rectangle when `0 <= x <= w` and `0 <= y <= h`.
 */
export function toLocalPoint(rect: RotatedRect, point: Point): Point {
  const rotated = rotatePoint(point, rectCentre(rect), -rect.r);
  return { x: rotated.x - rect.x, y: rotated.y - rect.y };
}

/** The inverse of `toLocalPoint`. */
export function fromLocalPoint(rect: RotatedRect, local: Point): Point {
  return rotatePoint({ x: rect.x + local.x, y: rect.y + local.y }, rectCentre(rect), rect.r);
}

/** Whether a world point is inside the rotated rectangle, grown by `tolerance` on every side. */
export function containsPoint(rect: RotatedRect, point: Point, tolerance = 0): boolean {
  const local = toLocalPoint(rect, point);
  return (
    local.x >= -tolerance &&
    local.y >= -tolerance &&
    local.x <= rect.w + tolerance &&
    local.y <= rect.h + tolerance
  );
}

export function unionRect(a: Rect, b: Rect): Rect {
  const x = Math.min(a.x, b.x);
  const y = Math.min(a.y, b.y);
  return {
    x,
    y,
    w: Math.max(a.x + a.w, b.x + b.w) - x,
    h: Math.max(a.y + a.h, b.y + b.h) - y,
  };
}

/** The smallest rectangle containing all of them; undefined for none. */
export function unionRects(rects: readonly Rect[]): Rect | undefined {
  let result: Rect | undefined;
  for (const rect of rects) result = result ? unionRect(result, rect) : { ...rect };
  return result;
}

/** Grows (or, when negative, shrinks) a rectangle by `amount` on every side. */
export function expandRect(rect: Rect, amount: number): Rect {
  return {
    x: rect.x - amount,
    y: rect.y - amount,
    w: Math.max(0, rect.w + 2 * amount),
    h: Math.max(0, rect.h + 2 * amount),
  };
}
