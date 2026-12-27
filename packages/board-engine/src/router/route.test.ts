import { describe, it, expect } from 'vitest';
import { createRng } from '../testing/index.ts';
import type { Point, Rect } from '../geometry/rect.ts';
import { anchorOnRect } from './anchors.ts';
import type { ConcreteSide } from './anchors.ts';
import {
  curveThrough,
  distanceToPolyline,
  flattenCubics,
  orthogonalize,
  polylineMidpoint,
  route,
  simplifyPolyline,
} from './route.ts';

const A: Rect = { x: 0, y: 0, w: 100, h: 60 };
const B: Rect = { x: 300, y: 40, w: 100, h: 60 };
const SIDES: ConcreteSide[] = ['t', 'r', 'b', 'l'];

function anchor(rect: Rect, side: ConcreteSide): Point {
  return anchorOnRect({ ...rect, r: 0 }, side, 0.5);
}

function segmentCrossesInterior(rect: Rect, a: Point, b: Point): boolean {
  if (Math.abs(a.y - b.y) < 1e-6) {
    const x0 = Math.min(a.x, b.x);
    const x1 = Math.max(a.x, b.x);
    return a.y > rect.y && a.y < rect.y + rect.h && x1 > rect.x && x0 < rect.x + rect.w;
  }
  const y0 = Math.min(a.y, b.y);
  const y1 = Math.max(a.y, b.y);
  return a.x > rect.x && a.x < rect.x + rect.w && y1 > rect.y && y0 < rect.y + rect.h;
}

function outward(side: ConcreteSide): Point {
  if (side === 't') return { x: 0, y: -1 };
  if (side === 'b') return { x: 0, y: 1 };
  if (side === 'l') return { x: -1, y: 0 };
  return { x: 1, y: 0 };
}

describe('route shapes', () => {
  it('straight is the two end points', () => {
    const r = route('straight', { x: 0, y: 0 }, 'r', { x: 50, y: 20 }, 'l');
    expect(r.points).toEqual([
      { x: 0, y: 0 },
      { x: 50, y: 20 },
    ]);
    expect(r.curves).toEqual([]);
  });

  it('curved has one cubic leaving and arriving along the sides', () => {
    const s = anchor(A, 'r');
    const e = anchor(B, 'l');
    const r = route('curved', s, 'r', e, 'l');
    expect(r.curves).toHaveLength(1);
    const curve = r.curves[0];
    expect(curve?.p0).toEqual(s);
    expect(curve?.p1).toEqual(e);
    expect((curve?.c1.x ?? 0) > s.x).toBe(true);
    expect(curve?.c1.y).toBe(s.y);
    expect((curve?.c2.x ?? 0) < e.x).toBe(true);
    expect(r.points[0]).toEqual(s);
    expect(r.points[r.points.length - 1]).toEqual(e);
    expect(r.points.length).toBe(17);
  });

  it('elbow facing sides is a Z with the turn between the items', () => {
    const r = route('elbow', anchor(A, 'r'), 'r', anchor(B, 'l'), 'l', [A, B]);
    expect(r.points).toEqual([
      { x: 100, y: 30 },
      { x: 200, y: 30 },
      { x: 200, y: 70 },
      { x: 300, y: 70 },
    ]);
  });

  it('elbow perpendicular sides is a single bend when it fits', () => {
    const below: Rect = { x: 200, y: 200, w: 100, h: 60 };
    const r = route('elbow', anchor(A, 'r'), 'r', anchor(below, 't'), 't', [A, below]);
    expect(r.points).toEqual([
      { x: 100, y: 30 },
      { x: 250, y: 30 },
      { x: 250, y: 200 },
    ]);
  });

  it('elbow going back around uses five segments', () => {
    // leaves the right of A but the target sits to the left, entering its right side
    const left: Rect = { x: -300, y: 200, w: 100, h: 60 };
    const r = route('elbow', anchor(A, 'r'), 'r', anchor(left, 'r'), 'r', [A, left]);
    expect(r.points.length - 1).toBeLessThanOrEqual(5);
    expect(r.points.length - 1).toBeGreaterThanOrEqual(3);
  });

  it('auto sides face the other end', () => {
    const r = route('elbow', { x: 100, y: 30 }, 'auto', { x: 300, y: 70 }, 'auto');
    expect(r.points[1]?.y).toBe(30);
    expect(r.points[r.points.length - 2]?.y).toBe(70);
  });

  it('coincident ends do not loop', () => {
    const r = route('elbow', { x: 5, y: 5 }, 'r', { x: 5, y: 5 }, 'l');
    expect(r.points).toHaveLength(2);
  });
});

describe('elbow property', () => {
  it('has at most five axis-aligned segments, leaves and enters perpendicular, avoids both items', () => {
    const rng = createRng(20261031);
    let checked = 0;
    for (let n = 0; n < 600; n += 1) {
      const a: Rect = {
        x: Math.floor(rng() * 400),
        y: Math.floor(rng() * 400),
        w: 40 + Math.floor(rng() * 160),
        h: 30 + Math.floor(rng() * 120),
      };
      const b: Rect = {
        x: Math.floor(rng() * 400),
        y: Math.floor(rng() * 400),
        w: 40 + Math.floor(rng() * 160),
        h: 30 + Math.floor(rng() * 120),
      };
      const gap = 2;
      const apart =
        a.x + a.w + gap <= b.x ||
        b.x + b.w + gap <= a.x ||
        a.y + a.h + gap <= b.y ||
        b.y + b.h + gap <= a.y;
      if (!apart) continue;
      const sa = SIDES[Math.floor(rng() * 4)] ?? 't';
      const sb = SIDES[Math.floor(rng() * 4)] ?? 't';
      const s = anchor(a, sa);
      const e = anchor(b, sb);
      const r = route('elbow', s, sa, e, sb, [a, b]);
      const pts = r.points;
      expect(pts[0]).toEqual(s);
      expect(pts[pts.length - 1]).toEqual(e);
      const segments = pts.length - 1;
      expect(segments).toBeLessThanOrEqual(5);
      for (let i = 1; i < pts.length; i += 1) {
        const p = pts[i - 1];
        const q = pts[i];
        if (!p || !q) throw new Error('missing point');
        expect(Math.abs(p.x - q.x) < 1e-6 || Math.abs(p.y - q.y) < 1e-6).toBe(true);
        expect(segmentCrossesInterior(a, p, q)).toBe(false);
        expect(segmentCrossesInterior(b, p, q)).toBe(false);
      }
      const p1 = pts[1];
      const pl = pts[pts.length - 2];
      if (!p1 || !pl) throw new Error('short route');
      const out = outward(sa);
      expect(Math.sign(p1.x - s.x)).toBe(out.x);
      expect(Math.sign(p1.y - s.y)).toBe(out.y);
      const into = outward(sb);
      expect(Math.sign(pl.x - e.x)).toBe(into.x);
      expect(Math.sign(pl.y - e.y)).toBe(into.y);
      checked += 1;
    }
    expect(checked).toBeGreaterThan(200);
  });
});

describe('polyline helpers', () => {
  it('simplifies and orthogonalizes', () => {
    expect(
      simplifyPolyline([
        { x: 0, y: 0 },
        { x: 5, y: 0 },
        { x: 10, y: 0 },
        { x: 10, y: 0 },
        { x: 10, y: 5 },
      ]),
    ).toEqual([
      { x: 0, y: 0 },
      { x: 10, y: 0 },
      { x: 10, y: 5 },
    ]);
    expect(
      orthogonalize([
        { x: 0, y: 0 },
        { x: 10, y: 10 },
      ]),
    ).toEqual([
      { x: 0, y: 0 },
      { x: 10, y: 0 },
      { x: 10, y: 10 },
    ]);
  });

  it('finds the midpoint and distances', () => {
    const line = [
      { x: 0, y: 0 },
      { x: 10, y: 0 },
      { x: 10, y: 10 },
    ];
    expect(polylineMidpoint(line)).toEqual({ x: 10, y: 0 });
    expect(distanceToPolyline(line, { x: 5, y: 3 })).toBe(3);
    expect(distanceToPolyline(line, { x: 13, y: 5 })).toBe(3);
    expect(distanceToPolyline([], { x: 0, y: 0 })).toBe(Infinity);
  });

  it('curves through points', () => {
    const through = [
      { x: 0, y: 0 },
      { x: 50, y: 40 },
      { x: 100, y: 0 },
    ];
    const curves = curveThrough(through);
    expect(curves).toHaveLength(2);
    const flat = flattenCubics(curves);
    expect(flat[0]).toEqual(through[0]);
    expect(flat[16]?.x).toBeCloseTo(50);
    expect(flat[16]?.y).toBeCloseTo(40);
  });
});
