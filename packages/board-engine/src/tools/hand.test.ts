import { describe, expect, it } from 'vitest';
import { screenToWorld } from '../geometry/viewport.ts';
import { countTransactions } from '../store/fixtures.ts';
import { drag, geometry, id, key, pointer, rig, toolsBoard } from './fixtures.ts';

describe('hand tool and viewport', () => {
  it('drag pans the viewport and never writes', () => {
    const r = rig();
    toolsBoard(r.doc);
    key(r, 'h');
    expect(r.c.tool).toBe('hand');
    const count = countTransactions(r.doc, () => {
      pointer(r, 'down', { x: 100, y: 100 });
      pointer(r, 'move', { x: 130, y: 90 });
      pointer(r, 'up', { x: 130, y: 90 });
    });
    expect(count).toBe(0);
    expect(r.store.viewport).toEqual({ x: 30, y: -10, zoom: 1 });
  });

  it('holding Space pans temporarily over any tool, then restores it', () => {
    const r = rig();
    toolsBoard(r.doc);
    key(r, ' ');
    expect(r.c.panning).toBe(true);
    // The world point under the pointer moves with the viewport, so use screen = world here.
    const down = r.c.pointer({
      type: 'down',
      world: { x: 50, y: 50 },
      screen: { x: 50, y: 50 },
      shift: false,
      alt: false,
      meta: false,
      button: 0,
      time: 1,
    });
    expect(down.cursor).toBe('grabbing');
    r.c.pointer({
      type: 'move',
      world: { x: 80, y: 70 },
      screen: { x: 80, y: 70 },
      shift: false,
      alt: false,
      meta: false,
      button: 0,
      time: 2,
    });
    r.c.pointer({
      type: 'up',
      world: { x: 80, y: 70 },
      screen: { x: 80, y: 70 },
      shift: false,
      alt: false,
      meta: false,
      button: 0,
      time: 3,
    });
    expect(r.store.viewport).toEqual({ x: 30, y: 20, zoom: 1 });
    expect(geometry(r, id('A'))).toEqual([0, 0, 100, 100, 0, null]);
    key(r, ' ', {}, 'up');
    expect(r.c.panning).toBe(false);
    expect(r.c.tool).toBe('select');
  });

  it('the middle button pans', () => {
    const r = rig();
    drag(r, { x: 0, y: 0 }, { x: 20, y: 5 }, { button: 1 });
    expect(r.store.viewport.x).toBe(20);
  });

  it('wheel pans, and pinch or Cmd zooms around the cursor', () => {
    const r = rig();
    r.c.wheel({ screen: { x: 100, y: 100 }, deltaX: 10, deltaY: 20, meta: false });
    expect(r.store.viewport).toEqual({ x: -10, y: -20, zoom: 1 });
    const cursor = { x: 300, y: 200 };
    const before = screenToWorld(r.store.viewport, cursor);
    r.c.wheel({ screen: cursor, deltaX: 0, deltaY: -50, meta: true });
    expect(r.store.viewport.zoom).toBeGreaterThan(1);
    const after = screenToWorld(r.store.viewport, cursor);
    expect(after.x).toBeCloseTo(before.x, 6);
    expect(after.y).toBeCloseTo(before.y, 6);
  });

  it('+, -, 1, 2 and 0 change the viewport and emit a zoom effect', () => {
    const r = rig();
    toolsBoard(r.doc);
    r.c.setViewSize({ width: 1000, height: 800 });
    const zoomIn = key(r, '+');
    expect(zoomIn.effects).toEqual([{ type: 'zoom', mode: 'in' }]);
    expect(r.store.viewport.zoom).toBeCloseTo(1.25);
    key(r, '-');
    key(r, '-');
    expect(r.store.viewport.zoom).toBeCloseTo(0.8);
    key(r, '0');
    expect(r.store.viewport.zoom).toBeCloseTo(1);
    key(r, '1');
    // The board is 700 x 600 around; it fits at most at 100%.
    expect(r.store.viewport.zoom).toBeLessThanOrEqual(1);
    r.store.select([id('A')]);
    key(r, '2');
    expect(r.store.viewport.zoom).toBeGreaterThan(1);
    const centre = screenToWorld(r.store.viewport, { x: 500, y: 400 });
    expect(centre.x).toBeCloseTo(50);
    expect(centre.y).toBeCloseTo(50);
  });
});
