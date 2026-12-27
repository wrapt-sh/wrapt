import type { Point, Rect } from '../geometry/rect.ts';
import type { Side } from '../model/types.ts';

export type RouteShape = 'straight' | 'elbow' | 'curved';

/** One cubic Bezier segment (`bezierCurveTo(c1, c2, p1)` after a `moveTo(p0)`). */
export interface Cubic {
  p0: Point;
  c1: Point;
  c2: Point;
  p1: Point;
}

export interface Route {
  shape: RouteShape;
  /**
   * The polyline of the route: its vertices for a straight or elbow connector, and the
   * flattened curve for a curved one (what hit testing and bounds use).
   */
  points: Point[];
  /** The cubic segments of a curved route (empty for the other shapes). */
  curves: Cubic[];
}

/** Length of the stub a connector leaves an item with before it may turn. */
export const ELBOW_STUB = 20;
const BEND_COST = 10_000;
const CURVE_STEPS = 16;
const EPS = 1e-6;

// Directions: 0 right, 1 down, 2 left, 3 up (y grows downwards).
const DX = [1, 0, -1, 0] as const;
const DY = [0, 1, 0, -1] as const;

function sideDir(side: 't' | 'r' | 'b' | 'l'): number {
  if (side === 'r') return 0;
  if (side === 'b') return 1;
  if (side === 'l') return 2;
  return 3;
}

function dirOfVector(dx: number, dy: number): number {
  if (Math.abs(dx) >= Math.abs(dy)) return dx >= 0 ? 0 : 2;
  return dy >= 0 ? 1 : 3;
}

function resolveDir(side: Side, from: Point, toward: Point): number {
  if (side === 'auto') return dirOfVector(toward.x - from.x, toward.y - from.y);
  return sideDir(side);
}

function stepX(dir: number): number {
  return DX[dir] ?? 0;
}

function stepY(dir: number): number {
  return DY[dir] ?? 0;
}

function same(a: number, b: number): boolean {
  return Math.abs(a - b) < EPS;
}

// ---------------------------------------------------------------- polyline helpers

/** Removes repeated points and the middle point of every straight run. */
export function simplifyPolyline(points: readonly Point[]): Point[] {
  const out: Point[] = [];
  for (const point of points) {
    const last = out[out.length - 1];
    if (last && same(last.x, point.x) && same(last.y, point.y)) continue;
    out.push({ x: point.x, y: point.y });
  }
  const result: Point[] = [];
  for (const [index, point] of out.entries()) {
    const prev = result[result.length - 1];
    const next = out[index + 1];
    if (prev && next) {
      const cross =
        (point.x - prev.x) * (next.y - point.y) - (point.y - prev.y) * (next.x - point.x);
      const dot = (point.x - prev.x) * (next.x - point.x) + (point.y - prev.y) * (next.y - point.y);
      if (Math.abs(cross) < EPS && dot > 0) continue;
    }
    result.push(point);
  }
  return result;
}

export function polylineLength(points: readonly Point[]): number {
  let length = 0;
  for (let i = 1; i < points.length; i += 1) {
    const a = points[i - 1];
    const b = points[i];
    if (a && b) length += Math.hypot(b.x - a.x, b.y - a.y);
  }
  return length;
}

/** The point halfway along the polyline (by length); the connector label sits here. */
export function polylineMidpoint(points: readonly Point[]): Point {
  const first = points[0];
  if (!first) return { x: 0, y: 0 };
  const half = polylineLength(points) / 2;
  let walked = 0;
  for (let i = 1; i < points.length; i += 1) {
    const a = points[i - 1];
    const b = points[i];
    if (!a || !b) continue;
    const length = Math.hypot(b.x - a.x, b.y - a.y);
    if (walked + length >= half && length > 0) {
      const t = (half - walked) / length;
      return { x: a.x + (b.x - a.x) * t, y: a.y + (b.y - a.y) * t };
    }
    walked += length;
  }
  return points[points.length - 1] ?? first;
}

function segmentDistance(p: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lengthSq = dx * dx + dy * dy;
  const t =
    lengthSq === 0 ? 0 : Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / lengthSq));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

/** The distance from a point to the nearest part of a polyline (Infinity for no points). */
export function distanceToPolyline(points: readonly Point[], point: Point): number {
  const only = points[0];
  if (points.length === 1 && only) return Math.hypot(point.x - only.x, point.y - only.y);
  let best = Infinity;
  for (let i = 1; i < points.length; i += 1) {
    const a = points[i - 1];
    const b = points[i];
    if (a && b) best = Math.min(best, segmentDistance(point, a, b));
  }
  return best;
}

// ---------------------------------------------------------------- curves

function cubicAt(c: Cubic, t: number): Point {
  const u = 1 - t;
  const a = u * u * u;
  const b = 3 * u * u * t;
  const d = 3 * u * t * t;
  const e = t * t * t;
  return {
    x: a * c.p0.x + b * c.c1.x + d * c.c2.x + e * c.p1.x,
    y: a * c.p0.y + b * c.c1.y + d * c.c2.y + e * c.p1.y,
  };
}

/** Samples cubic segments into a polyline (each segment in 16 steps). */
export function flattenCubics(curves: readonly Cubic[]): Point[] {
  const first = curves[0];
  if (!first) return [];
  const points: Point[] = [{ ...first.p0 }];
  for (const curve of curves) {
    for (let i = 1; i <= CURVE_STEPS; i += 1) points.push(cubicAt(curve, i / CURVE_STEPS));
  }
  return points;
}

/** A smooth curve (Catmull-Rom as cubic Beziers) through all the points. */
export function curveThrough(points: readonly Point[]): Cubic[] {
  const curves: Cubic[] = [];
  for (let i = 0; i + 1 < points.length; i += 1) {
    const p1 = points[i];
    const p2 = points[i + 1];
    if (!p1 || !p2) continue;
    const p0 = points[i - 1] ?? p1;
    const p3 = points[i + 2] ?? p2;
    curves.push({
      p0: p1,
      c1: { x: p1.x + (p2.x - p0.x) / 6, y: p1.y + (p2.y - p0.y) / 6 },
      c2: { x: p2.x - (p3.x - p1.x) / 6, y: p2.y - (p3.y - p1.y) / 6 },
      p1: p2,
    });
  }
  return curves;
}

function curvedRoute(start: Point, startDir: number, end: Point, endDir: number): Cubic[] {
  const distance = Math.hypot(end.x - start.x, end.y - start.y);
  const k = Math.min(240, Math.max(20, distance / 2));
  return [
    {
      p0: start,
      c1: { x: start.x + stepX(startDir) * k, y: start.y + stepY(startDir) * k },
      c2: { x: end.x + stepX(endDir) * k, y: end.y + stepY(endDir) * k },
      p1: end,
    },
  ];
}

// ---------------------------------------------------------------- elbow

class MinHeap {
  private readonly items: { key: number; value: number }[] = [];

  get size(): number {
    return this.items.length;
  }

  push(key: number, value: number): void {
    const items = this.items;
    items.push({ key, value });
    let i = items.length - 1;
    while (i > 0) {
      const parent = (i - 1) >> 1;
      const a = items[i];
      const b = items[parent];
      if (!a || !b || b.key <= a.key) break;
      items[i] = b;
      items[parent] = a;
      i = parent;
    }
  }

  pop(): { key: number; value: number } | undefined {
    const items = this.items;
    const top = items[0];
    const last = items.pop();
    if (!top || !last) return top;
    if (items.length > 0) {
      items[0] = last;
      let i = 0;
      for (;;) {
        const l = 2 * i + 1;
        const r = l + 1;
        let m = i;
        const cur = items[m];
        const left = items[l];
        const right = items[r];
        if (left && cur && left.key < cur.key) m = l;
        const best = items[m];
        if (right && best && right.key < best.key) m = r;
        if (m === i) break;
        const a = items[i];
        const b = items[m];
        if (!a || !b) break;
        items[i] = b;
        items[m] = a;
        i = m;
      }
    }
    return top;
  }
}

function addCoordinate(list: number[], value: number): void {
  if (!list.some((existing) => same(existing, value))) list.push(value);
}

function indexOfCoordinate(list: readonly number[], value: number): number {
  return list.findIndex((existing) => same(existing, value));
}

function strictlyInside(rect: Rect, x: number, y: number): boolean {
  return x > rect.x && x < rect.x + rect.w && y > rect.y && y < rect.y + rect.h;
}

function closedContains(rect: Rect, p: Point): boolean {
  return (
    p.x >= rect.x - EPS &&
    p.x <= rect.x + rect.w + EPS &&
    p.y >= rect.y - EPS &&
    p.y <= rect.y + rect.h + EPS
  );
}

// Whether an axis-aligned segment passes through the open interior of the rectangle.
function crossesInterior(rect: Rect, ax: number, ay: number, bx: number, by: number): boolean {
  if (same(ay, by)) {
    const x0 = Math.min(ax, bx);
    const x1 = Math.max(ax, bx);
    return ay > rect.y && ay < rect.y + rect.h && x1 > rect.x && x0 < rect.x + rect.w;
  }
  const y0 = Math.min(ay, by);
  const y1 = Math.max(ay, by);
  return ax > rect.x && ax < rect.x + rect.w && y1 > rect.y && y0 < rect.y + rect.h;
}

function fallbackElbow(start: Point, startDir: number, end: Point): Point[] {
  if (startDir === 0 || startDir === 2) {
    const mx = (start.x + end.x) / 2;
    return [start, { x: mx, y: start.y }, { x: mx, y: end.y }, end];
  }
  const my = (start.y + end.y) / 2;
  return [start, { x: start.x, y: my }, { x: end.x, y: my }, end];
}

/**
 * The classic orthogonal route: it leaves the start perpendicular to its side, arrives at the end
 * perpendicular to its side, turns as little as possible (at most four bends, five segments),
 * and never passes through the interior of an obstacle (the two endpoint items). Found by a
 * shortest-path search (fewest bends first, then length, then turns near the middle) over the
 * grid of the interesting x and y coordinates.
 */
function elbowRoute(
  start: Point,
  startDir: number,
  end: Point,
  endDir: number,
  obstacles: readonly Rect[],
): Point[] {
  if (same(start.x, end.x) && same(start.y, end.y)) return [start, end];
  const xs: number[] = [];
  const ys: number[] = [];
  addCoordinate(xs, start.x);
  addCoordinate(xs, end.x);
  addCoordinate(ys, start.y);
  addCoordinate(ys, end.y);
  addCoordinate(xs, start.x + stepX(startDir) * ELBOW_STUB);
  addCoordinate(ys, start.y + stepY(startDir) * ELBOW_STUB);
  addCoordinate(xs, end.x + stepX(endDir) * ELBOW_STUB);
  addCoordinate(ys, end.y + stepY(endDir) * ELBOW_STUB);
  addCoordinate(xs, (start.x + end.x) / 2);
  addCoordinate(ys, (start.y + end.y) / 2);
  for (const rect of obstacles) {
    addCoordinate(xs, rect.x - ELBOW_STUB);
    addCoordinate(xs, rect.x + rect.w + ELBOW_STUB);
    addCoordinate(ys, rect.y - ELBOW_STUB);
    addCoordinate(ys, rect.y + rect.h + ELBOW_STUB);
  }
  const [r0, r1] = obstacles;
  if (r0 && r1) {
    if (r0.x + r0.w < r1.x) addCoordinate(xs, (r0.x + r0.w + r1.x) / 2);
    else if (r1.x + r1.w < r0.x) addCoordinate(xs, (r1.x + r1.w + r0.x) / 2);
    if (r0.y + r0.h < r1.y) addCoordinate(ys, (r0.y + r0.h + r1.y) / 2);
    else if (r1.y + r1.h < r0.y) addCoordinate(ys, (r1.y + r1.h + r0.y) / 2);
  }
  xs.sort((a, b) => a - b);
  ys.sort((a, b) => a - b);
  const sx = indexOfCoordinate(xs, start.x);
  const sy = indexOfCoordinate(ys, start.y);
  const ex = indexOfCoordinate(xs, end.x);
  const ey = indexOfCoordinate(ys, end.y);
  const nx = xs.length;
  const ny = ys.length;
  const startFree = obstacles.filter((rect) => closedContains(rect, start));
  const endFree = obstacles.filter((rect) => closedContains(rect, end));
  const arrive = (endDir + 2) % 4;
  const midX = (start.x + end.x) / 2;
  const midY = (start.y + end.y) / 2;

  const stateOf = (ix: number, iy: number, dir: number): number => (iy * nx + ix) * 4 + dir;
  const dist = new Array<number>(nx * ny * 4).fill(Infinity);
  const prev = new Array<number>(nx * ny * 4).fill(-1);
  const heap = new MinHeap();
  const first = stateOf(sx, sy, startDir);
  dist[first] = 0;
  heap.push(0, first);
  let goal = -1;

  const blocked = (ax: number, ay: number, bx: number, by: number, exempt: readonly Rect[]) =>
    obstacles.some((rect) => !exempt.includes(rect) && crossesInterior(rect, ax, ay, bx, by));

  for (;;) {
    const top = heap.pop();
    if (!top) break;
    const state = top.value;
    if ((dist[state] ?? Infinity) < top.key) continue;
    const dir = state % 4;
    const cell = (state - dir) / 4;
    const ix = cell % nx;
    const iy = (cell - ix) / nx;
    if (ix === ex && iy === ey) {
      goal = state;
      break;
    }
    const atStart = ix === sx && iy === sy && state === first;
    for (let nd = 0; nd < 4; nd += 1) {
      if (nd === (dir + 2) % 4) continue;
      if (atStart && nd !== startDir) continue;
      const jx = ix + stepX(nd);
      const jy = iy + stepY(nd);
      if (jx < 0 || jy < 0 || jx >= nx || jy >= ny) continue;
      const ax = xs[ix];
      const ay = ys[iy];
      const bx = xs[jx];
      const by = ys[jy];
      if (ax === undefined || ay === undefined || bx === undefined || by === undefined) continue;
      const intoEnd = jx === ex && jy === ey;
      if (intoEnd && nd !== arrive) continue;
      const exempt: Rect[] = [];
      if (atStart) exempt.push(...startFree);
      if (intoEnd) exempt.push(...endFree);
      if (blocked(ax, ay, bx, by, exempt)) continue;
      if (!intoEnd && obstacles.some((rect) => strictlyInside(rect, bx, by))) continue;
      let cost = Math.abs(bx - ax) + Math.abs(by - ay);
      if (nd !== dir) cost += BEND_COST + 0.001 * (Math.abs(ax - midX) + Math.abs(ay - midY));
      const next = stateOf(jx, jy, nd);
      const total = (dist[state] ?? Infinity) + cost;
      if (total < (dist[next] ?? Infinity)) {
        dist[next] = total;
        prev[next] = state;
        heap.push(total, next);
      }
    }
  }
  if (goal < 0) return fallbackElbow(start, startDir, end);
  const points: Point[] = [];
  for (let state = goal; state >= 0; state = prev[state] ?? -1) {
    const dir = state % 4;
    const cell = (state - dir) / 4;
    const ix = cell % nx;
    const iy = (cell - ix) / nx;
    points.push({ x: xs[ix] ?? start.x, y: ys[iy] ?? start.y });
  }
  points.reverse();
  return simplifyPolyline(points);
}

export interface OrthogonalizeOptions {
  /** The first corner goes vertically first (the start leaves through a top or bottom side). */
  firstVertical?: boolean;
  /** The last leg arrives horizontally (the end sits on a left or right side). */
  arriveHorizontal?: boolean;
}

/**
 * Turns a polyline into an orthogonal one by adding a corner (horizontal first) where needed. The
 * result passes through every input point, has only axis-aligned segments and no repeated points.
 */
export function orthogonalize(
  points: readonly Point[],
  options: OrthogonalizeOptions = {},
): Point[] {
  const out: Point[] = [];
  const lastIndex = points.length - 1;
  for (const [index, point] of points.entries()) {
    const last = out[out.length - 1];
    if (last && !same(last.x, point.x) && !same(last.y, point.y)) {
      const vertical =
        (index === 1 && options.firstVertical === true) ||
        (index === lastIndex && options.arriveHorizontal === true);
      out.push(vertical ? { x: last.x, y: point.y } : { x: point.x, y: last.y });
    }
    out.push(point);
  }
  return simplifyPolyline(out);
}

/**
 * Routes a connector between two world points. The sides are WORLD sides (axis aligned): the
 * edge of the item each end sits on, which fixes the direction the connector leaves or enters
 * by; `auto` picks the side facing the other end. `obstacles` are the rectangles the elbow
 * route must not cross (the two endpoint items); the other shapes ignore them.
 */
export function route(
  shape: RouteShape,
  start: Point,
  startSide: Side,
  end: Point,
  endSide: Side,
  obstacles: readonly Rect[] = [],
): Route {
  const startDir = resolveDir(startSide, start, end);
  const endDir = resolveDir(endSide, end, start);
  if (shape === 'straight') {
    return { shape, points: [start, end], curves: [] };
  }
  if (shape === 'curved') {
    const curves = curvedRoute(start, startDir, end, endDir);
    return { shape, points: flattenCubics(curves), curves };
  }
  return { shape, points: elbowRoute(start, startDir, end, endDir, obstacles), curves: [] };
}
