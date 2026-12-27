import { describe, expect, it } from 'vitest';
import { snapWaypoint } from './waypoint-snap.ts';

const p = (x: number, y: number) => ({ x, y });

describe('snapWaypoint', () => {
  it('snaps to the grid when the grid is on', () => {
    const r = snapWaypoint(p(43, 58), { zoom: 1, grid: true, gridSize: 20 });
    expect(r.point).toEqual(p(40, 60));
  });

  it('does not snap to the grid when the grid is off', () => {
    const r = snapWaypoint(p(43, 58), { zoom: 1, grid: false, gridSize: 20 });
    expect(r).toEqual({ point: p(43, 58), guides: [] });
  });

  it('uses a 20 unit grid by default', () => {
    expect(snapWaypoint(p(41, 19), { zoom: 1, grid: true }).point).toEqual(p(40, 20));
  });

  it('aligns to other waypoints and endpoint anchors within 5 / zoom', () => {
    const others = [p(100, 300)];
    const anchors = [p(500, 40)];
    const r = snapWaypoint(p(103, 44), { zoom: 1, others, anchors });
    expect(r.point).toEqual(p(100, 40));
    expect(r.guides).toHaveLength(2);
    expect(r.guides.map((g) => g.axis).sort()).toEqual(['x', 'y']);
    const gx = r.guides.find((g) => g.axis === 'x');
    expect(gx?.pos).toBe(100);
    const gy = r.guides.find((g) => g.axis === 'y');
    expect(gy?.pos).toBe(40);
  });

  it('keeps the threshold in screen pixels', () => {
    const others = [p(100, 300)];
    expect(snapWaypoint(p(104, 0), { zoom: 1, others }).point.x).toBe(100);
    expect(snapWaypoint(p(104, 0), { zoom: 2, others }).point.x).toBe(104);
    expect(snapWaypoint(p(109, 0), { zoom: 0.5, others }).point.x).toBe(100);
    expect(snapWaypoint(p(109, 0), { zoom: 1, others }).point.x).toBe(109);
  });

  it('prefers the nearest line and aligns over the grid on that axis', () => {
    const others = [p(97, 0), p(101, 0)];
    const r = snapWaypoint(p(100, 0), { zoom: 1, others, grid: true, gridSize: 20 });
    expect(r.point.x).toBe(101);
    // x aligned (not the grid at 100); y falls back to the grid
    const g = snapWaypoint(p(103, 12), { zoom: 1, others: [p(101, 500)], grid: true });
    expect(g.point).toEqual(p(101, 20));
    expect(g.guides.map((q) => q.axis)).toEqual(['x']);
  });

  it('does nothing when snapping is off', () => {
    const r = snapWaypoint(p(103, 44), {
      zoom: 1,
      enabled: false,
      grid: true,
      others: [p(100, 40)],
      anchors: [p(100, 40)],
    });
    expect(r).toEqual({ point: p(103, 44), guides: [] });
  });

  it('is a no-op without candidates or with a bad zoom', () => {
    expect(snapWaypoint(p(7, 9), { zoom: 1 })).toEqual({ point: p(7, 9), guides: [] });
    expect(snapWaypoint(p(103, 0), { zoom: Number.NaN, others: [p(100, 0)] }).point.x).toBe(100);
  });
});
