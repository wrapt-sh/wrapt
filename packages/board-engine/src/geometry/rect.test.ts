import { describe, expect, it } from 'vitest';
import { createRng } from '../testing/index.ts';
import {
  containsPoint,
  expandRect,
  fromLocalPoint,
  pointsBBox,
  rectContainsRect,
  rectCorners,
  rectsIntersect,
  rotatedBBox,
  rotatedRectsIntersect,
  toLocalPoint,
  unionRect,
  unionRects,
} from './rect.ts';

describe('rotated rectangles', () => {
  it('rotates the corners around the centre, clockwise on screen', () => {
    const corners = rectCorners({ x: 0, y: 0, w: 100, h: 50, r: 90 });
    const expected = [
      [75, -25],
      [75, 75],
      [25, 75],
      [25, -25],
    ];
    corners.forEach((corner, i) => {
      expect(corner.x).toBeCloseTo(expected[i]?.[0] ?? NaN, 9);
      expect(corner.y).toBeCloseTo(expected[i]?.[1] ?? NaN, 9);
    });
  });

  it('computes the bounding box of a rotated rectangle', () => {
    expect(rotatedBBox({ x: 10, y: 20, w: 100, h: 50, r: 0 })).toEqual({
      x: 10,
      y: 20,
      w: 100,
      h: 50,
    });
    expect(rotatedBBox({ x: 10, y: 20, w: 100, h: 50, r: 360 })).toEqual({
      x: 10,
      y: 20,
      w: 100,
      h: 50,
    });
    const quarter = rotatedBBox({ x: 0, y: 0, w: 100, h: 50, r: 90 });
    expect(quarter.x).toBeCloseTo(25, 9);
    expect(quarter.y).toBeCloseTo(-25, 9);
    expect(quarter.w).toBeCloseTo(50, 9);
    expect(quarter.h).toBeCloseTo(100, 9);
    const diagonal = rotatedBBox({ x: 0, y: 0, w: 100, h: 100, r: 45 });
    expect(diagonal.w).toBeCloseTo(100 * Math.SQRT2, 9);
    expect(diagonal.x).toBeCloseTo(50 - (100 * Math.SQRT2) / 2, 9);
  });

  it('is symmetric in the sign of the angle for a square', () => {
    const a = rotatedBBox({ x: 0, y: 0, w: 80, h: 80, r: 30 });
    const b = rotatedBBox({ x: 0, y: 0, w: 80, h: 80, r: -30 });
    expect(a.w).toBeCloseTo(b.w, 9);
    expect(a.h).toBeCloseTo(b.h, 9);
  });

  it('tests points against the rotated shape, with tolerance', () => {
    const rect = { x: 0, y: 0, w: 100, h: 20, r: 45 };
    // The centre is inside; the unrotated top-left corner is outside after rotating.
    expect(containsPoint(rect, { x: 50, y: 10 })).toBe(true);
    expect(containsPoint(rect, { x: 0, y: 0 })).toBe(false);
    expect(containsPoint({ ...rect, r: 0 }, { x: 0, y: 0 })).toBe(true);
    expect(containsPoint({ ...rect, r: 0 }, { x: -2, y: -2 })).toBe(false);
    expect(containsPoint({ ...rect, r: 0 }, { x: -2, y: -2 }, 3)).toBe(true);
    // Inside the bounding box but off the shape.
    const box = rotatedBBox(rect);
    expect(containsPoint(rect, { x: box.x + 1, y: box.y + 1 })).toBe(false);
  });

  it('converts between world and item-local points', () => {
    const rect = { x: 40, y: 60, w: 200, h: 100, r: 30 };
    const centre = toLocalPoint(rect, { x: 140, y: 110 });
    expect(centre.x).toBeCloseTo(100, 9);
    expect(centre.y).toBeCloseTo(50, 9);
    const rng = createRng(11);
    for (let i = 0; i < 50; i += 1) {
      const local = { x: rng() * 300 - 50, y: rng() * 200 - 50 };
      const world = fromLocalPoint(rect, local);
      const back = toLocalPoint(rect, world);
      expect(back.x).toBeCloseTo(local.x, 8);
      expect(back.y).toBeCloseTo(local.y, 8);
    }
    expect(toLocalPoint({ ...rect, r: 0 }, { x: 50, y: 70 })).toEqual({ x: 10, y: 10 });
  });
});

describe('rectangle relations', () => {
  it('intersects axis-aligned rectangles, touching included', () => {
    const a = { x: 0, y: 0, w: 10, h: 10 };
    expect(rectsIntersect(a, { x: 10, y: 10, w: 5, h: 5 })).toBe(true);
    expect(rectsIntersect(a, { x: 10.01, y: 0, w: 5, h: 5 })).toBe(false);
    expect(rectsIntersect(a, { x: 2, y: 2, w: 1, h: 1 })).toBe(true);
    expect(rectContainsRect(a, { x: 2, y: 2, w: 8, h: 8 })).toBe(true);
    expect(rectContainsRect(a, { x: 2, y: 2, w: 9, h: 8 })).toBe(false);
  });

  it('separates rotated rectangles whose boxes overlap', () => {
    const bar = { x: 0, y: 0, w: 200, h: 10, r: 45 };
    const corner = { x: 30, y: 50, w: 20, h: 20, r: 0 };
    // The corner square sits inside the bar's bounding box but not on the bar.
    expect(rectsIntersect(rotatedBBox(bar), corner)).toBe(true);
    expect(rotatedRectsIntersect(bar, corner)).toBe(false);
    expect(rotatedRectsIntersect(bar, { x: 85, y: -10, w: 30, h: 30, r: 0 })).toBe(true);
    expect(rotatedRectsIntersect(bar, bar)).toBe(true);
    expect(rotatedRectsIntersect({ ...bar, r: 0 }, { ...corner, r: 0 })).toBe(false);
  });

  it('agrees with a brute-force polygon test on random rectangles', () => {
    const rng = createRng(5);
    const rand = (): { x: number; y: number; w: number; h: number; r: number } => ({
      x: rng() * 200,
      y: rng() * 200,
      w: 5 + rng() * 80,
      h: 5 + rng() * 80,
      r: rng() * 360,
    });
    for (let i = 0; i < 300; i += 1) {
      const a = rand();
      const b = rand();
      // Sample-based reference: a point of b's boundary inside a (or the other way round).
      const inside = (p: typeof a, q: typeof a): boolean =>
        rectCorners(q).some((corner) => containsPoint(p, corner, 1e-9)) ||
        containsPoint(q, { x: p.x + p.w / 2, y: p.y + p.h / 2 }) ||
        containsPoint(p, { x: q.x + q.w / 2, y: q.y + q.h / 2 });
      if (inside(a, b)) expect(rotatedRectsIntersect(a, b)).toBe(true);
      if (!rectsIntersect(rotatedBBox(a), rotatedBBox(b))) {
        expect(rotatedRectsIntersect(a, b)).toBe(false);
      }
    }
  });
});

describe('union and bbox', () => {
  it('unions rectangles', () => {
    expect(unionRect({ x: 0, y: 0, w: 10, h: 10 }, { x: 5, y: -5, w: 20, h: 8 })).toEqual({
      x: 0,
      y: -5,
      w: 25,
      h: 15,
    });
    expect(unionRects([])).toBeUndefined();
    expect(unionRects([{ x: 1, y: 2, w: 3, h: 4 }])).toEqual({ x: 1, y: 2, w: 3, h: 4 });
  });

  it('boxes points', () => {
    expect(pointsBBox([])).toBeUndefined();
    expect(
      pointsBBox([
        { x: 3, y: 4 },
        { x: -1, y: 9 },
      ]),
    ).toEqual({ x: -1, y: 4, w: 4, h: 5 });
  });

  it('expands and shrinks', () => {
    expect(expandRect({ x: 10, y: 10, w: 20, h: 20 }, 5)).toEqual({ x: 5, y: 5, w: 30, h: 30 });
    expect(expandRect({ x: 10, y: 10, w: 20, h: 20 }, -30)).toEqual({ x: 40, y: 40, w: 0, h: 0 });
  });
});
