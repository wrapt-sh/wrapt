import { describe, it, expect } from 'vitest';
import { snapMove, snapResize } from './snap.ts';

const other = { x: 200, y: 200, w: 100, h: 60 };

describe('snapMove', () => {
  it('snaps within 5 / zoom world units at zoom 0.5, 1 and 2', () => {
    // moving left edge is 4 units from the other's left edge (x = 200)
    const moving = { x: 196, y: 0, w: 50, h: 50 };
    expect(snapMove(moving, [other], { zoom: 1 }).dx).toBe(4);
    // at zoom 2 the limit is 2.5 units: no snap
    expect(snapMove(moving, [other], { zoom: 2 }).dx).toBe(0);
    // at zoom 0.5 the limit is 10 units: a 9 unit gap snaps
    expect(snapMove({ x: 191, y: 0, w: 50, h: 50 }, [other], { zoom: 0.5 }).dx).toBe(9);
    expect(snapMove({ x: 191, y: 0, w: 50, h: 50 }, [other], { zoom: 1 }).dx).toBe(0);
  });

  it('does not snap beyond the threshold', () => {
    const result = snapMove({ x: 120, y: 0, w: 50, h: 50 }, [other], { zoom: 1 });
    expect(result).toEqual({ dx: 0, dy: 0, guides: [] });
  });

  it('matches centres and right edges, and picks the nearest line', () => {
    // centre x of moving = 223 -> other centre 250? no; right edge 297 -> other right 300
    const moving = { x: 247, y: 400, w: 50, h: 40 };
    const result = snapMove(moving, [other], { zoom: 1 });
    expect(result.dx).toBe(3);
    const centre = snapMove({ x: 226, y: 400, w: 50, h: 40 }, [other], { zoom: 1 });
    expect(centre.dx).toBe(-1); // centre 251 -> 250
  });

  it('snaps y with top, middle and bottom lines', () => {
    const moving = { x: 0, y: 232, w: 50, h: 50 };
    // middle y = 257 -> other middle 230? other lines: 200, 230, 260; moving lines 232, 257, 282
    const result = snapMove(moving, [other], { zoom: 1 });
    expect(result.dy).toBe(-2); // 232 -> 230 (top to middle)
  });

  it('reports guides at the snapped position spanning both rects', () => {
    const moving = { x: 197, y: 0, w: 50, h: 50 };
    const result = snapMove(moving, [other], { zoom: 1 });
    expect(result.dx).toBe(3);
    expect(result.guides).toContainEqual({ axis: 'x', pos: 200, from: 0, to: 260 });
  });

  it('snaps to the grid only when no item snaps on that axis', () => {
    const moving = { x: 197, y: 33, w: 50, h: 50 };
    const result = snapMove(moving, [other], { zoom: 1, grid: true });
    expect(result.dx).toBe(3); // item snap wins on x
    expect(result.dy).toBe(7); // grid on y: 33 -> 40
    expect(snapMove(moving, [], { zoom: 1, grid: true, gridSize: 10 })).toEqual({
      dx: 3,
      dy: -3,
      guides: [],
    });
    expect(snapMove(moving, [], { zoom: 1 })).toEqual({ dx: 0, dy: 0, guides: [] });
  });
});

describe('snapResize', () => {
  const rect = { x: 0, y: 0, w: 100, h: 100 };
  it('snaps the dragged edges only', () => {
    const resized = { x: 0, y: 0, w: 197, h: 100 };
    const r = snapResize(resized, 'e', [other], { zoom: 1 });
    expect(r.rect).toEqual({ x: 0, y: 0, w: 200, h: 100 });
    expect(r.guides.some((g) => g.axis === 'x' && g.pos === 200)).toBe(true);
    // the west handle leaves the east edge alone
    expect(snapResize(resized, 'w', [other], { zoom: 1 }).rect).toEqual(resized);
  });

  it('handles corner handles on both axes', () => {
    const r = snapResize({ x: 0, y: 0, w: 298, h: 262 }, 'se', [other], { zoom: 1 });
    expect(r.rect).toEqual({ x: 0, y: 0, w: 300, h: 260 });
    const nw = snapResize({ x: 198, y: 203, w: 102, h: 57 }, 'nw', [other], { zoom: 1 });
    expect(nw.rect).toEqual({ x: 200, y: 200, w: 100, h: 60 });
  });

  it('uses the grid when nothing is near and never inverts', () => {
    expect(
      snapResize({ x: 0, y: 0, w: 93, h: 47 }, 'se', [], { zoom: 1, grid: true }).rect,
    ).toEqual({ x: 0, y: 0, w: 100, h: 40 });
    const r = snapResize(rect, 'e', [{ x: -3, y: 0, w: 2, h: 2 }], { zoom: 8 });
    expect(r.rect.w).toBeGreaterThan(0);
  });

  it('respects zoom for the threshold', () => {
    const resized = { x: 0, y: 0, w: 197, h: 100 };
    expect(snapResize(resized, 'e', [other], { zoom: 2 }).rect).toEqual(resized);
  });
});
