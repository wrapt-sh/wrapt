import { describe, expect, it } from 'vitest';
import { createRng } from '../testing/index.ts';
import {
  MAX_ZOOM,
  MIN_ZOOM,
  clampZoom,
  fitRect,
  panBy,
  screenToWorld,
  setZoomAround,
  visibleWorldRect,
  worldToScreen,
  zoomAround,
  zoomToRect,
} from './viewport.ts';

describe('viewport maths', () => {
  it('clamps the zoom to 2%..800%', () => {
    expect(MIN_ZOOM).toBe(0.02);
    expect(MAX_ZOOM).toBe(8);
    expect(clampZoom(0.001)).toBe(0.02);
    expect(clampZoom(100)).toBe(8);
    expect(clampZoom(1.5)).toBe(1.5);
    expect(clampZoom(Number.NaN)).toBe(1);
  });

  it('converts screen and world points both ways', () => {
    const viewport = { x: 100, y: -50, zoom: 2 };
    expect(worldToScreen(viewport, { x: 10, y: 20 })).toEqual({ x: 120, y: -10 });
    expect(screenToWorld(viewport, { x: 120, y: -10 })).toEqual({ x: 10, y: 20 });
    const rng = createRng(3);
    for (let i = 0; i < 50; i += 1) {
      const v = { x: rng() * 500 - 250, y: rng() * 500 - 250, zoom: 0.05 + rng() * 7 };
      const p = { x: rng() * 1000, y: rng() * 1000 };
      const back = worldToScreen(v, screenToWorld(v, p));
      expect(back.x).toBeCloseTo(p.x, 8);
      expect(back.y).toBeCloseTo(p.y, 8);
    }
  });

  it('keeps the world point under the cursor fixed while zooming', () => {
    const rng = createRng(9);
    for (let i = 0; i < 200; i += 1) {
      const v = { x: rng() * 400 - 200, y: rng() * 400 - 200, zoom: 0.05 + rng() * 6 };
      const cursor = { x: rng() * 1200, y: rng() * 800 };
      const factor = 0.2 + rng() * 4;
      const before = screenToWorld(v, cursor);
      const next = zoomAround(v, cursor, factor);
      const after = screenToWorld(next, cursor);
      expect(after.x).toBeCloseTo(before.x, 7);
      expect(after.y).toBeCloseTo(before.y, 7);
      expect(next.zoom).toBeGreaterThanOrEqual(MIN_ZOOM);
      expect(next.zoom).toBeLessThanOrEqual(MAX_ZOOM);
    }
  });

  it('clamps at the limits and still keeps the point fixed', () => {
    const v = { x: 10, y: 20, zoom: 7 };
    const cursor = { x: 300, y: 200 };
    const next = zoomAround(v, cursor, 10);
    expect(next.zoom).toBe(8);
    const a = screenToWorld(v, cursor);
    const b = screenToWorld(next, cursor);
    expect(b.x).toBeCloseTo(a.x, 9);
    expect(zoomAround({ x: 0, y: 0, zoom: 0.03 }, cursor, 0.1).zoom).toBe(0.02);
  });

  it('sets an absolute zoom around a point and pans', () => {
    const v = { x: 0, y: 0, zoom: 1 };
    const next = setZoomAround(v, { x: 50, y: 50 }, 2);
    expect(next).toEqual({ x: -50, y: -50, zoom: 2 });
    expect(setZoomAround(v, { x: 0, y: 0 }, 50).zoom).toBe(8);
    expect(panBy(v, 5, -7)).toEqual({ x: 5, y: -7, zoom: 1 });
  });

  it('reports the visible world rectangle', () => {
    expect(visibleWorldRect({ x: -200, y: -100, zoom: 2 }, { width: 800, height: 400 })).toEqual({
      x: 100,
      y: 50,
      w: 400,
      h: 200,
    });
  });
});

describe('fit and zoom to rectangle', () => {
  const size = { width: 1000, height: 600 };

  it('fits a large rectangle centred with padding', () => {
    const rect = { x: 0, y: 0, w: 4000, h: 1000 };
    const v = fitRect(size, rect, 50);
    expect(v.zoom).toBeCloseTo(900 / 4000, 9);
    const centre = worldToScreen(v, { x: 2000, y: 500 });
    expect(centre.x).toBeCloseTo(500, 9);
    expect(centre.y).toBeCloseTo(300, 9);
    const topLeft = worldToScreen(v, { x: 0, y: 0 });
    expect(topLeft.x).toBeCloseTo(50, 9);
  });

  it('limits by the tighter side', () => {
    const v = fitRect(size, { x: 0, y: 0, w: 500, h: 3000 }, 0);
    expect(v.zoom).toBeCloseTo(0.2, 9);
  });

  it('does not magnify a small rectangle for fit, but zoomToRect may', () => {
    const rect = { x: 100, y: 100, w: 100, h: 100 };
    expect(fitRect(size, rect, 20).zoom).toBe(1);
    expect(zoomToRect(size, rect, 20).zoom).toBeCloseTo(5.6, 9);
    expect(zoomToRect(size, { x: 0, y: 0, w: 1, h: 1 }).zoom).toBe(8);
    expect(zoomToRect(size, { x: 0, y: 0, w: 10, h: 10 }, 20).zoom).toBe(8);
  });

  it('clamps to the minimum zoom and handles degenerate rectangles', () => {
    expect(fitRect(size, { x: 0, y: 0, w: 1e7, h: 1e7 }).zoom).toBe(0.02);
    const point = fitRect(size, { x: 10, y: 20, w: 0, h: 0 });
    expect(point.zoom).toBe(1);
    expect(worldToScreen(point, { x: 10, y: 20 })).toEqual({ x: 500, y: 300 });
    const line = fitRect(size, { x: 0, y: 0, w: 2000, h: 0 }, 0);
    expect(line.zoom).toBeCloseTo(0.5, 9);
    expect(
      fitRect({ width: 30, height: 30 }, { x: 0, y: 0, w: 100, h: 100 }, 40).zoom,
    ).toBeGreaterThan(0);
  });
});
