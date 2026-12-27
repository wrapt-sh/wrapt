import type { WorldRect } from './items.ts';
import type { Side } from './types.ts';

export interface Point {
  x: number;
  y: number;
}

function rotateAbout(point: Point, centre: Point, degrees: number): Point {
  if (degrees === 0) return point;
  const angle = (degrees * Math.PI) / 180;
  const cos = Math.cos(angle);
  const sin = Math.sin(angle);
  const dx = point.x - centre.x;
  const dy = point.y - centre.y;
  return { x: centre.x + dx * cos - dy * sin, y: centre.y + dx * sin + dy * cos };
}

function centreOf(rect: WorldRect): Point {
  return { x: rect.x + rect.w / 2, y: rect.y + rect.h / 2 };
}

function facingSide(rect: WorldRect, toward: Point): Exclude<Side, 'auto'> {
  const centre = centreOf(rect);
  const dx = toward.x - centre.x;
  const dy = toward.y - centre.y;
  const nx = rect.w > 0 ? Math.abs(dx) / rect.w : Math.abs(dx);
  const ny = rect.h > 0 ? Math.abs(dy) / rect.h : Math.abs(dy);
  if (nx >= ny) return dx >= 0 ? 'r' : 'l';
  return dy >= 0 ? 'b' : 't';
}

function sidePoint(rect: WorldRect, side: Exclude<Side, 'auto'>, o: number): Point {
  if (side === 't') return { x: rect.x + o * rect.w, y: rect.y };
  if (side === 'b') return { x: rect.x + o * rect.w, y: rect.y + rect.h };
  if (side === 'l') return { x: rect.x, y: rect.y + o * rect.h };
  return { x: rect.x + rect.w, y: rect.y + o * rect.h };
}

/**
 * The world point a connector end occupies on an item's world rect: the point at offset `o` along
 * the side `s`, or, for side `auto`, the middle of the side that faces `toward` (the middle of the
 * rect when the other end is unknown). The item's rotation is applied around its centre.
 */
export function anchorPoint(rect: WorldRect, side: Side, offset: number, toward?: Point): Point {
  const o = Math.min(1, Math.max(0, offset));
  let point: Point;
  if (side === 'auto') {
    point = toward ? sidePoint(rect, facingSide(rect, toward), 0.5) : centreOf(rect);
  } else {
    point = sidePoint(rect, side, o);
  }
  return rotateAbout(point, centreOf(rect), rect.r);
}
