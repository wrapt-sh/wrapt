import { anchorPoint } from '../model/anchor-point.ts';
import type { WorldRect } from '../model/items.ts';
import type { Side } from '../model/types.ts';
import { rectCentre, rotatePoint, toLocalPoint } from '../geometry/rect.ts';
import type { Point } from '../geometry/rect.ts';

export type ConcreteSide = Exclude<Side, 'auto'>;

export const SIDES: readonly ConcreteSide[] = ['t', 'r', 'b', 'l'];

// Outward normal angle of each side of an unrotated rectangle, degrees clockwise from +x (y down).
const SIDE_ANGLE: Record<ConcreteSide, number> = { r: 0, b: 90, l: 180, t: 270 };
const ANGLE_SIDE: readonly ConcreteSide[] = ['r', 'b', 'l', 't'];

function sideFromAngle(degrees: number): ConcreteSide {
  const index = ((Math.round(degrees / 90) % 4) + 4) % 4;
  return ANGLE_SIDE[index] ?? 'r';
}

/** The point at `offset` (0..1) along a side of a rect, rotation applied (delete.ts anchorPoint). */
export function anchorOnRect(rect: WorldRect, side: Side, offset: number, toward?: Point): Point {
  return anchorPoint(rect, side, offset, toward);
}

/** The unit vector pointing out of a side, in world space (rotation applied). */
export function sideNormal(side: ConcreteSide, rotation = 0): Point {
  const angle = ((SIDE_ANGLE[side] + rotation) * Math.PI) / 180;
  return { x: Math.cos(angle), y: Math.sin(angle) };
}

/** The world side (axis aligned: the nearest of the four) a local side of a rotated rect faces. */
export function worldSide(side: ConcreteSide, rotation: number): ConcreteSide {
  return sideFromAngle(SIDE_ANGLE[side] + rotation);
}

// The local side whose outward normal is closest to a world direction.
function localSideFacing(rect: WorldRect, direction: Point): ConcreteSide {
  const local = rotatePoint(direction, { x: 0, y: 0 }, -rect.r);
  const angle = (Math.atan2(local.y, local.x) * 180) / Math.PI;
  return sideFromAngle(angle);
}

function distanceToSegment(p: Point, a: Point, b: Point): number {
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  const lengthSq = dx * dx + dy * dy;
  const t =
    lengthSq === 0 ? 0 : Math.max(0, Math.min(1, ((p.x - a.x) * dx + (p.y - a.y) * dy) / lengthSq));
  return Math.hypot(p.x - (a.x + t * dx), p.y - (a.y + t * dy));
}

/** The side of a (possibly rotated) rect closest to a world point; ties go to t, r, b, l. */
export function nearestSide(rect: WorldRect, point: Point): ConcreteSide {
  const local = toLocalPoint(rect, point);
  const corners: Record<ConcreteSide, [Point, Point]> = {
    t: [
      { x: 0, y: 0 },
      { x: rect.w, y: 0 },
    ],
    r: [
      { x: rect.w, y: 0 },
      { x: rect.w, y: rect.h },
    ],
    b: [
      { x: 0, y: rect.h },
      { x: rect.w, y: rect.h },
    ],
    l: [
      { x: 0, y: 0 },
      { x: 0, y: rect.h },
    ],
  };
  let best: ConcreteSide = 't';
  let bestDistance = Infinity;
  for (const side of SIDES) {
    const [a, b] = corners[side];
    const distance = distanceToSegment(local, a, b);
    if (distance < bestDistance - 1e-9) {
      best = side;
      bestDistance = distance;
    }
  }
  return best;
}

/** The four connection dots of an item: the middle of each side, rotation applied. */
export function connectionDots(rect: WorldRect): { side: ConcreteSide; point: Point }[] {
  return SIDES.map((side) => ({ side, point: anchorOnRect(rect, side, 0.5) }));
}

/**
 * The sides (local to each rect) that face each other: the world direction between the centres
 * decides, normalised by the rect sizes so a wide pair connects left to right and a tall pair top
 * to bottom.
 */
export function autoSides(a: WorldRect, b: WorldRect): { a: ConcreteSide; b: ConcreteSide } {
  const ca = rectCentre(a);
  const cb = rectCentre(b);
  const dx = cb.x - ca.x;
  const dy = cb.y - ca.y;
  const nx = Math.abs(dx) / Math.max(1, (a.w + b.w) / 2);
  const ny = Math.abs(dy) / Math.max(1, (a.h + b.h) / 2);
  const toB: Point = nx >= ny ? { x: dx >= 0 ? 1 : -1, y: 0 } : { x: 0, y: dy >= 0 ? 1 : -1 };
  return {
    a: localSideFacing(a, toB),
    b: localSideFacing(b, { x: -toB.x, y: -toB.y }),
  };
}
