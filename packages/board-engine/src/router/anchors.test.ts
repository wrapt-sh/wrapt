import { describe, it, expect } from 'vitest';
import {
  anchorOnRect,
  autoSides,
  connectionDots,
  nearestSide,
  sideNormal,
  worldSide,
} from './anchors.ts';

const a = { x: 0, y: 0, w: 100, h: 50, r: 0 };

describe('anchors', () => {
  it('places points along sides', () => {
    expect(anchorOnRect(a, 't', 0.25)).toEqual({ x: 25, y: 0 });
    expect(anchorOnRect(a, 'r', 0.5)).toEqual({ x: 100, y: 25 });
    expect(anchorOnRect(a, 'b', 1)).toEqual({ x: 100, y: 50 });
    expect(anchorOnRect(a, 'auto', 0.5, { x: 500, y: 25 })).toEqual({ x: 100, y: 25 });
  });

  it('applies rotation', () => {
    const rotated = { ...a, r: 90 };
    const p = anchorOnRect(rotated, 't', 0.5);
    // the top side of a 90 degree rotated rect faces +x: centre (50,25), distance 25 above
    expect(p.x).toBeCloseTo(75);
    expect(p.y).toBeCloseTo(25);
    expect(worldSide('t', 90)).toBe('r');
    expect(worldSide('l', 180)).toBe('r');
    expect(worldSide('r', 0)).toBe('r');
    const n = sideNormal('t', 90);
    expect(n.x).toBeCloseTo(1);
    expect(n.y).toBeCloseTo(0);
  });

  it('finds the nearest side, also for rotated rects', () => {
    expect(nearestSide(a, { x: 50, y: -10 })).toBe('t');
    expect(nearestSide(a, { x: 140, y: 25 })).toBe('r');
    expect(nearestSide(a, { x: 50, y: 70 })).toBe('b');
    expect(nearestSide(a, { x: -30, y: 25 })).toBe('l');
    expect(nearestSide({ ...a, r: 90 }, { x: 120, y: 25 })).toBe('t');
  });

  it('has four dots at side middles', () => {
    const dots = connectionDots(a);
    expect(dots.map((d) => d.side)).toEqual(['t', 'r', 'b', 'l']);
    expect(dots[0]?.point).toEqual({ x: 50, y: 0 });
    expect(dots[3]?.point).toEqual({ x: 0, y: 25 });
  });

  it('chooses facing sides', () => {
    const right = { x: 300, y: 0, w: 100, h: 50, r: 0 };
    expect(autoSides(a, right)).toEqual({ a: 'r', b: 'l' });
    expect(autoSides(right, a)).toEqual({ a: 'l', b: 'r' });
    const below = { x: 0, y: 300, w: 100, h: 50, r: 0 };
    expect(autoSides(a, below)).toEqual({ a: 'b', b: 't' });
    expect(autoSides(below, a)).toEqual({ a: 't', b: 'b' });
  });

  it('returns local sides for rotated rects', () => {
    const right = { x: 300, y: 0, w: 100, h: 50, r: 0 };
    // rotated 90: local top faces world right, so the facing side is local t
    expect(autoSides({ ...a, r: 90 }, right).a).toBe('t');
  });
});
