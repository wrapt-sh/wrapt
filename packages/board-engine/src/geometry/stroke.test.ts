import { describe, expect, it } from 'vitest';
import type { Point } from './rect.ts';
import {
  fitStrokePoints,
  readStrokePoints,
  round1,
  simplifyPoints,
  strokeBase,
  strokeHit,
  strokeLocalPoints,
  strokeShapeOf,
  strokeWidth,
} from './stroke.ts';
import type { Geometry } from '../model/types.ts';
import { distanceToPolyline } from '../router/route.ts';

function line(count: number): Point[] {
  return Array.from({ length: count }, (_, index) => ({ x: index, y: 2 * index }));
}

function zigzag(count: number): Point[] {
  return Array.from({ length: count }, (_, index) => ({ x: index, y: index % 2 === 0 ? 0 : 10 }));
}

describe('simplifyPoints', () => {
  it('reduces a straight run to its ends', () => {
    expect(simplifyPoints(line(100), 0.5)).toEqual([
      { x: 0, y: 0 },
      { x: 99, y: 198 },
    ]);
  });

  it('keeps a corner', () => {
    const points = [
      { x: 0, y: 0 },
      { x: 5, y: 0 },
      { x: 10, y: 0 },
      { x: 10, y: 5 },
      { x: 10, y: 10 },
    ];
    expect(simplifyPoints(points, 0.5)).toEqual([
      { x: 0, y: 0 },
      { x: 10, y: 0 },
      { x: 10, y: 10 },
    ]);
  });

  it('leaves short lists and a zero tolerance alone', () => {
    expect(simplifyPoints([{ x: 1, y: 1 }], 1)).toEqual([{ x: 1, y: 1 }]);
    expect(simplifyPoints(line(5), 0)).toHaveLength(5);
  });
});

describe('fitStrokePoints', () => {
  it('keeps at most 1000 points and both ends', () => {
    const points = zigzag(3000);
    const fitted = fitStrokePoints(points);
    expect(fitted.length).toBeLessThanOrEqual(1000);
    expect(fitted[0]).toEqual(points[0]);
    expect(fitted[fitted.length - 1]).toEqual(points[points.length - 1]);
  });

  it('leaves a small stroke as simplified', () => {
    expect(fitStrokePoints(line(50))).toHaveLength(2);
  });
});

describe('strokeShapeOf', () => {
  it('stores points relative to the box, in a base space equal to the box', () => {
    const shape = strokeShapeOf([
      { x: 10, y: 20 },
      { x: 30, y: 60 },
    ]);
    expect(shape).toEqual({
      box: { x: 10, y: 20, w: 20, h: 40 },
      bw: 20,
      bh: 40,
      pts: [0, 0, 20, 40],
    });
  });

  it('rounds to 0.1 and gives a flat stroke a base size of at least 1', () => {
    const shape = strokeShapeOf([
      { x: 0.04, y: 5 },
      { x: 10.26, y: 5 },
    ]);
    expect(shape?.pts).toEqual([0, 0, 10.2, 0]);
    expect(shape?.bh).toBe(1);
    expect(round1(0.04)).toBe(0);
    expect(round1(10.26)).toBe(10.3);
  });

  it('turns one point into a 1 x 1 dot and refuses nothing or non-finite points', () => {
    expect(strokeShapeOf([{ x: 5, y: 6 }])).toEqual({
      box: { x: 5, y: 6, w: 1, h: 1 },
      bw: 1,
      bh: 1,
      pts: [0, 0],
    });
    expect(strokeShapeOf([])).toBeUndefined();
    expect(strokeShapeOf([{ x: Number.NaN, y: 1 }])).toBeUndefined();
  });
});

describe('stroke mapping', () => {
  const g: Geometry = [0, 0, 200, 100, 0, null];

  it('maps the base space through the geometry', () => {
    const item = { g, d: { pts: [0, 0, 50, 25], bw: 100, bh: 50 } };
    expect(strokeLocalPoints(item)).toEqual([
      { x: 0, y: 0 },
      { x: 100, y: 50 },
    ]);
    expect(strokeLocalPoints(item, { w: 100, h: 50 })).toEqual([
      { x: 0, y: 0 },
      { x: 50, y: 25 },
    ]);
  });

  it('falls back to the item size without a base space', () => {
    expect(strokeBase({ g, d: {} })).toEqual({ bw: 200, bh: 100 });
    expect(strokeBase({ g, d: { bw: 0, bh: -3 } })).toEqual({ bw: 200, bh: 100 });
    expect(strokeBase({ g, d: { bw: 40, bh: 20 } })).toEqual({ bw: 40, bh: 20 });
  });

  it('reads pairs only and ignores junk', () => {
    expect(readStrokePoints({ pts: [1, 2, 3] })).toEqual([{ x: 1, y: 2 }]);
    expect(readStrokePoints({ pts: [1, 'a', 3, 4] })).toEqual([{ x: 3, y: 4 }]);
    expect(readStrokePoints({ pts: 'x' })).toEqual([]);
    expect(readStrokePoints({})).toEqual([]);
  });

  it('clamps the width to 1..24', () => {
    expect(strokeWidth({})).toBe(3);
    expect(strokeWidth({ width: 0 })).toBe(1);
    expect(strokeWidth({ width: 99 })).toBe(24);
    expect(strokeWidth({ width: 6 })).toBe(6);
  });
});

describe('distanceToPolyline', () => {
  it('measures to the nearest segment, end point or single point', () => {
    const path = [
      { x: 0, y: 0 },
      { x: 10, y: 0 },
    ];
    expect(distanceToPolyline(path, { x: 5, y: 3 })).toBe(3);
    expect(distanceToPolyline(path, { x: 13, y: 4 })).toBe(5);
    expect(distanceToPolyline([{ x: 1, y: 1 }], { x: 4, y: 5 })).toBe(5);
    expect(distanceToPolyline([], { x: 0, y: 0 })).toBe(Number.POSITIVE_INFINITY);
  });
});

describe('strokeHit', () => {
  const item = {
    g: [100, 100, 100, 100, 0, null] as Geometry,
    s: { width: 4 },
    d: { pts: [0, 0, 100, 100], bw: 100, bh: 100 },
  };
  const world = { x: 100, y: 100, w: 100, h: 100, r: 0 };

  it('hits near the line and misses inside the box away from it', () => {
    expect(strokeHit(item, world, { x: 150, y: 150 })).toBe(true);
    expect(strokeHit(item, world, { x: 150, y: 152 })).toBe(true);
    expect(strokeHit(item, world, { x: 190, y: 110 })).toBe(false);
    expect(strokeHit(item, world, { x: 150, y: 155 })).toBe(false);
  });

  it('adds the tolerance', () => {
    expect(strokeHit(item, world, { x: 150, y: 155 }, 2)).toBe(true);
  });

  it('follows the item when it is rotated', () => {
    const turned = { ...world, r: 90 };
    // The diagonal now runs from the top right corner to the bottom left corner.
    expect(strokeHit(item, turned, { x: 170, y: 130 })).toBe(true);
    expect(strokeHit(item, turned, { x: 130, y: 130 })).toBe(false);
  });

  it('scales the points with the size of the item', () => {
    const wide = { x: 100, y: 100, w: 300, h: 100, r: 0 };
    expect(strokeHit(item, wide, { x: 250, y: 150 })).toBe(true);
    expect(strokeHit(item, wide, { x: 150, y: 150 })).toBe(false);
  });

  it('never hits a stroke without points', () => {
    expect(strokeHit({ ...item, d: {} }, world, { x: 150, y: 150 })).toBe(false);
  });
});
