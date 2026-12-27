import type { Rect } from '../geometry/rect.ts';

/** A snap guide line: `axis` 'x' is a vertical line at x = `pos` spanning y `from..to`. */
export interface Guide {
  axis: 'x' | 'y';
  pos: number;
  from: number;
  to: number;
}

export interface SnapOptions {
  /** The viewport zoom; the snap distance is 5 screen pixels, so `5 / zoom` world units. */
  zoom: number;
  /** Snap to the grid when no other item snaps on that axis. */
  grid?: boolean;
  gridSize?: number;
}

export interface SnapResult {
  dx: number;
  dy: number;
  guides: Guide[];
}

export type ResizeHandle = 'n' | 'ne' | 'e' | 'se' | 's' | 'sw' | 'w' | 'nw';

export interface SnapResizeResult {
  rect: Rect;
  guides: Guide[];
}

export const SNAP_PIXELS = 5;
export const DEFAULT_GRID_SIZE = 20;
const EPSILON = 1e-6;

function threshold(zoom: number): number {
  return SNAP_PIXELS / (Number.isFinite(zoom) && zoom > 0 ? zoom : 1);
}

function xLines(rect: Rect): [number, number, number] {
  return [rect.x, rect.x + rect.w / 2, rect.x + rect.w];
}

function yLines(rect: Rect): [number, number, number] {
  return [rect.y, rect.y + rect.h / 2, rect.y + rect.h];
}

interface Best {
  delta: number;
}

// The smallest-magnitude shift that brings one of `moving` onto one of `others`, within `limit`.
function bestShift(
  moving: readonly number[],
  others: readonly number[],
  limit: number,
): Best | undefined {
  let best: Best | undefined;
  for (const m of moving) {
    for (const o of others) {
      const delta = o - m;
      if (Math.abs(delta) > limit + EPSILON) continue;
      if (!best || Math.abs(delta) < Math.abs(best.delta) - EPSILON) best = { delta };
    }
  }
  return best;
}

function gridShift(value: number, size: number): number {
  return Math.round(value / size) * size - value;
}

// Guides for every moving line that now coincides with a line of another rect.
function guidesFor(axis: 'x' | 'y', moving: Rect, others: readonly Rect[]): Guide[] {
  const lines = axis === 'x' ? xLines : yLines;
  const span = (rect: Rect): [number, number] =>
    axis === 'x' ? [rect.y, rect.y + rect.h] : [rect.x, rect.x + rect.w];
  const guides = new Map<number, Guide>();
  for (const m of lines(moving)) {
    for (const other of others) {
      if (!lines(other).some((o) => Math.abs(o - m) < EPSILON)) continue;
      const [a0, a1] = span(moving);
      const [b0, b1] = span(other);
      const existing = guides.get(m);
      if (existing) {
        existing.from = Math.min(existing.from, b0);
        existing.to = Math.max(existing.to, b1);
      } else {
        guides.set(m, { axis, pos: m, from: Math.min(a0, b0), to: Math.max(a1, b1) });
      }
    }
  }
  return [...guides.values()].sort((a, b) => a.pos - b.pos);
}

/**
 * Snaps a rectangle being moved: its left, centre and right (top, middle, bottom) lines snap to
 * the same lines of the other rectangles within `5 / zoom` world units; with `grid` on, an axis
 * with no item snap snaps its top-left corner to the grid. Returns the shift to apply and the
 * guide lines to show at the snapped position.
 */
export function snapMove(
  movingRect: Rect,
  others: readonly Rect[],
  options: SnapOptions,
): SnapResult {
  const limit = threshold(options.zoom);
  const gridSize = options.gridSize ?? DEFAULT_GRID_SIZE;
  const bx = bestShift(xLines(movingRect), others.flatMap(xLines), limit);
  const by = bestShift(yLines(movingRect), others.flatMap(yLines), limit);
  let dx = bx?.delta ?? 0;
  let dy = by?.delta ?? 0;
  if (options.grid === true && gridSize > 0) {
    if (!bx) dx = gridShift(movingRect.x, gridSize);
    if (!by) dy = gridShift(movingRect.y, gridSize);
  }
  const moved: Rect = { ...movingRect, x: movingRect.x + dx, y: movingRect.y + dy };
  const guides = [
    ...(bx ? guidesFor('x', moved, others) : []),
    ...(by ? guidesFor('y', moved, others) : []),
  ];
  return { dx, dy, guides };
}

/**
 * Snaps the moving edges of a rectangle being resized by `handle` (the edges that handle drags)
 * to the lines of other rectangles, or to the grid when none is near. Returns the resized
 * rectangle; an edge never crosses its opposite edge.
 */
export function snapResize(
  rect: Rect,
  handle: ResizeHandle,
  others: readonly Rect[],
  options: SnapOptions,
): SnapResizeResult {
  const limit = threshold(options.zoom);
  const gridSize = options.gridSize ?? DEFAULT_GRID_SIZE;
  const useGrid = options.grid === true && gridSize > 0;
  let left = rect.x;
  let right = rect.x + rect.w;
  let top = rect.y;
  let bottom = rect.y + rect.h;
  const xs = others.flatMap(xLines);
  const ys = others.flatMap(yLines);
  let snappedX = false;
  let snappedY = false;
  const pick = (edge: number, lines: readonly number[]): { value: number; hit: boolean } => {
    const best = bestShift([edge], lines, limit);
    if (best) return { value: edge + best.delta, hit: true };
    return { value: useGrid ? edge + gridShift(edge, gridSize) : edge, hit: false };
  };
  if (handle.includes('w')) {
    const r = pick(left, xs);
    if (r.value < right) left = r.value;
    snappedX = r.hit;
  } else if (handle.includes('e')) {
    const r = pick(right, xs);
    if (r.value > left) right = r.value;
    snappedX = r.hit;
  }
  if (handle.includes('n')) {
    const r = pick(top, ys);
    if (r.value < bottom) top = r.value;
    snappedY = r.hit;
  } else if (handle.includes('s')) {
    const r = pick(bottom, ys);
    if (r.value > top) bottom = r.value;
    snappedY = r.hit;
  }
  const next: Rect = { x: left, y: top, w: right - left, h: bottom - top };
  const guides = [
    ...(snappedX ? guidesFor('x', next, others) : []),
    ...(snappedY ? guidesFor('y', next, others) : []),
  ];
  return { rect: next, guides };
}
