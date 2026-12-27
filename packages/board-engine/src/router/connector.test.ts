import { describe, it, expect } from 'vitest';
import { BoardIndex } from '../index-spatial/board-index.ts';
import { createBoardDoc } from '../model/doc.ts';
import { deleteItems, restoreWasEndpoints } from '../model/delete.ts';
import { addItem, setGeometry } from '../model/items.ts';
import type { BoardItem, Geometry } from '../model/types.ts';
import { makeItem } from '../testing/index.ts';
import {
  connectorBounds,
  connectorHitTest,
  makeBoardIndexOptions,
  resolveConnector,
} from './connector.ts';

function item(
  id: string,
  t: BoardItem['t'],
  g: Geometry,
  c: Record<string, unknown> | null = null,
): BoardItem {
  return {
    id,
    t,
    g,
    z: 'a0',
    lock: false,
    s: {},
    d: {},
    c,
    by: 'user:x',
    ts: 0,
    up: 0,
    pr: null,
    text: '',
  };
}

function board(...items: BoardItem[]): Map<string, BoardItem> {
  return new Map(items.map((i) => [i.id, i]));
}

const sa = (g: Geometry = [0, 0, 100, 60, 0, null]): BoardItem => item('sa', 'sticky', g);
const sb = (g: Geometry = [300, 40, 100, 60, 0, null]): BoardItem => item('sb', 'sticky', g);
const conn = (c: Record<string, unknown>): BoardItem =>
  item('cn', 'connector', [0, 0, 0, 0, 0, null], c);

describe('resolveConnector', () => {
  it('resolves attached ends with sides, offsets and auto sides', () => {
    const items = board(
      sa(),
      sb(),
      conn({
        a: { i: 'sa', s: 'r', o: 0.5 },
        b: { i: 'sb', s: 'auto', o: 0.5 },
        shape: 'straight',
      }),
    );
    const r = resolveConnector(items, 'cn');
    expect(r?.start.point).toEqual({ x: 100, y: 30 });
    expect(r?.end.point).toEqual({ x: 300, y: 70 });
    expect(r?.end.side).toBe('l');
    expect(r?.start.itemId).toBe('sa');
    expect(r?.bbox).toEqual({ x: 100, y: 30, w: 200, h: 40 });
    expect(r?.labelPoint).toEqual({ x: 200, y: 50 });
  });

  it('is undefined for non-connectors and unplaceable ends', () => {
    const items = board(sa(), conn({ a: { i: 'gone' }, b: { x: 1, y: 2 } }));
    expect(resolveConnector(items, 'sa')).toBeUndefined();
    expect(resolveConnector(items, 'nope')).toBeUndefined();
    expect(resolveConnector(items, 'cn')).toBeUndefined();
  });

  it('uses the pt hint of an end whose item is missing', () => {
    const items = board(
      sa(),
      conn({ a: { i: 'sa', s: 'r', o: 0.5 }, b: { i: 'gone', s: 'l', o: 0.5, pt: [500, 5] } }),
    );
    const r = resolveConnector(items, 'cn');
    expect(r?.end.point).toEqual({ x: 500, y: 5 });
    expect(r?.end.itemId).toBeUndefined();
  });

  it('handles free ends and treats `was` as attached when the item exists', () => {
    const free = board(sa(), conn({ a: { i: 'sa', s: 'r', o: 0.5 }, b: { x: 400, y: 30 } }));
    const r = resolveConnector(free, 'cn');
    expect(r?.end.point).toEqual({ x: 400, y: 30 });
    expect(r?.end.side).toBeUndefined();
    const withWas = board(
      sa(),
      sb([500, 100, 100, 60, 0, null]),
      conn({
        a: { i: 'sa', s: 'r', o: 0.5 },
        b: { x: 1, y: 1, was: { i: 'sb', s: 'l', o: 0.5 } },
        shape: 'straight',
      }),
    );
    const w = resolveConnector(withWas, 'cn');
    expect(w?.end.point).toEqual({ x: 500, y: 130 });
    expect(w?.end.itemId).toBe('sb');
    const gone = board(
      sa(),
      conn({ a: { i: 'sa', s: 'r', o: 0.5 }, b: { x: 1, y: 1, was: { i: 'sb', s: 'l', o: 0.5 } } }),
    );
    expect(resolveConnector(gone, 'cn')?.end.point).toEqual({ x: 1, y: 1 });
  });

  it('resolves frame-relative geometry to world', () => {
    const frame = item('fr', 'frame', [1000, 1000, 500, 500, 0, null]);
    const child = item('sa', 'sticky', [10, 10, 100, 60, 0, 'fr']);
    const items = board(
      frame,
      child,
      sb(),
      conn({ a: { i: 'sa', s: 'r', o: 0.5 }, b: { i: 'sb', s: 'l', o: 0.5 }, shape: 'straight' }),
    );
    expect(resolveConnector(items, 'cn')?.start.point).toEqual({ x: 1110, y: 1040 });
  });

  it('applies item rotation to the anchor', () => {
    const items = board(
      item('sa', 'sticky', [0, 0, 100, 60, 90, null]),
      sb(),
      conn({ a: { i: 'sa', s: 't', o: 0.5 }, b: { i: 'sb', s: 'l', o: 0.5 }, shape: 'elbow' }),
    );
    const r = resolveConnector(items, 'cn');
    expect(r?.start.point.x).toBeCloseTo(80);
    expect(r?.start.point.y).toBeCloseTo(30);
    // the local top side faces world right, so the elbow leaves to the right
    expect((r?.points[1]?.x ?? 0) > 80).toBe(true);
    expect(r?.points[1]?.y).toBeCloseTo(30);
  });

  it('routes through waypoints for every shape', () => {
    const ends = { a: { i: 'sa', s: 'r', o: 0.5 }, b: { i: 'sb', s: 'l', o: 0.5 } };
    for (const shape of ['straight', 'elbow', 'curved']) {
      const items = board(sa(), sb(), conn({ ...ends, shape, wp: [[200, 300]] }));
      const r = resolveConnector(items, 'cn');
      expect(r?.hasWaypoints).toBe(true);
      expect(r?.points.some((p) => Math.abs(p.x - 200) < 1e-6 && Math.abs(p.y - 300) < 1e-6)).toBe(
        true,
      );
      expect(r?.bbox.y).toBeLessThanOrEqual(30);
      expect((r?.bbox.y ?? 0) + (r?.bbox.h ?? 0)).toBeGreaterThanOrEqual(300);
    }
  });

  it('changes the route when an attached item moves', () => {
    const c = conn({ a: { i: 'sa', s: 'r', o: 0.5 }, b: { i: 'sb', s: 'l', o: 0.5 } });
    const before = resolveConnector(board(sa(), sb(), c), 'cn');
    const after = resolveConnector(board(sa(), sb([300, 400, 100, 60, 0, null]), c), 'cn');
    expect(before?.end.point).toEqual({ x: 300, y: 70 });
    expect(after?.end.point).toEqual({ x: 300, y: 430 });
    expect(after?.points).not.toEqual(before?.points);
  });
});

describe('hit test and bounds', () => {
  const items = board(
    sa(),
    sb(),
    conn({ a: { i: 'sa', s: 'r', o: 0.5 }, b: { i: 'sb', s: 'l', o: 0.5 }, shape: 'elbow' }),
  );
  const c = items.get('cn');
  if (!c) throw new Error('missing connector');

  it('hits near the route and misses far from it', () => {
    // the elbow runs (100,30) -> (200,30) -> (200,70) -> (300,70)
    expect(connectorHitTest(c, { x: 150, y: 33 }, 4, items)).toBe(true);
    expect(connectorHitTest(c, { x: 150, y: 45 }, 4, items)).toBe(false);
    expect(connectorHitTest(c, { x: 203, y: 50 }, 4, items)).toBe(true);
    // the middle of the box between the two ends is far from the route
    expect(connectorHitTest(c, { x: 150, y: 70 }, 4, items)).toBe(false);
  });

  it('reports the bounds of the route', () => {
    expect(connectorBounds(c, items)).toEqual({ x: 100, y: 30, w: 200, h: 40 });
    expect(connectorBounds(sa(), items)).toBeNull();
  });
});

describe('BoardIndex with the real router', () => {
  it('uses elbow bounds and exact hits, and follows moves and deletes', () => {
    const doc = createBoardDoc();
    addItem(doc, makeItem({ id: 'sa0000000001', g: [0, 0, 100, 60, 0, null] }));
    addItem(doc, makeItem({ id: 'sb0000000001', g: [300, 40, 100, 60, 0, null] }));
    addItem(
      doc,
      makeItem({
        id: 'cn0000000001',
        t: 'connector',
        g: [0, 0, 0, 0, 0, null],
        z: 'a9',
        c: {
          a: { i: 'sa0000000001', s: 'r', o: 0.5 },
          b: { i: 'sb0000000001', s: 'l', o: 0.5 },
          shape: 'elbow',
        },
      }),
    );
    const index = new BoardIndex(doc, makeBoardIndexOptions());
    // inside the box of the two ends but away from the route: no connector hit
    expect(index.hitTest({ x: 150, y: 70 })).toBeUndefined();
    expect(index.hitTest({ x: 150, y: 30 }, { tolerance: 3 })).toBe('cn0000000001');
    const before = index.entry('cn0000000001');
    expect([before?.minX, before?.maxY]).toEqual([100, 70]);
    setGeometry(doc, 'sb0000000001', [300, 400, 100, 60, 0, null]);
    const after = index.entry('cn0000000001');
    expect(after?.maxY).toBe(430);
    expect(index.hitTest({ x: 200, y: 200 }, { tolerance: 3 })).toBe('cn0000000001');
    deleteItems(doc, ['sb0000000001'], { frameChildren: 'keep' });
    expect(index.entry('cn0000000001')?.maxY).toBe(430);
    expect(restoreWasEndpoints(doc)).toBe(false);
    index.dispose();
  });
});

describe('elbow through waypoints', () => {
  const ends = { a: { i: 'sa', s: 'r', o: 0.5 }, b: { i: 'sb', s: 'l', o: 0.5 } };

  function onPolyline(points: { x: number; y: number }[], q: { x: number; y: number }): boolean {
    for (let i = 1; i < points.length; i += 1) {
      const p0 = points[i - 1];
      const p1 = points[i];
      if (!p0 || !p1) continue;
      const within =
        q.x >= Math.min(p0.x, p1.x) - 1e-6 &&
        q.x <= Math.max(p0.x, p1.x) + 1e-6 &&
        q.y >= Math.min(p0.y, p1.y) - 1e-6 &&
        q.y <= Math.max(p0.y, p1.y) + 1e-6;
      const axis = Math.abs(p0.x - p1.x) < 1e-6 || Math.abs(p0.y - p1.y) < 1e-6;
      if (within && axis) return true;
    }
    return false;
  }

  it('passes through every waypoint with axis-aligned segments and no duplicate points', () => {
    const wp = [
      [150, 200],
      [220, 260],
      [220, 40],
      [260, 10],
    ];
    const items = board(sa(), sb(), conn({ ...ends, shape: 'elbow', wp }));
    const r = resolveConnector(items, 'cn');
    const points = r?.points ?? [];
    expect(points.length).toBeGreaterThan(3);
    for (const [x, y] of wp) expect(onPolyline(points, { x: x ?? 0, y: y ?? 0 })).toBe(true);
    for (let i = 1; i < points.length; i += 1) {
      const p0 = points[i - 1];
      const p1 = points[i];
      expect(p0 && p1).toBeTruthy();
      if (!p0 || !p1) continue;
      expect(Math.abs(p0.x - p1.x) < 1e-6 || Math.abs(p0.y - p1.y) < 1e-6).toBe(true);
      expect(Math.abs(p0.x - p1.x) + Math.abs(p0.y - p1.y)).toBeGreaterThan(1e-6);
    }
    expect(points[0]).toEqual(r?.start.point);
    expect(points[points.length - 1]).toEqual(r?.end.point);
  });

  it('leaves an end through its own side and arrives through the end side', () => {
    // start on the bottom of sa, end on the left of sb: the first leg is vertical, the last horizontal
    const items = board(
      sa(),
      sb(),
      conn({
        a: { i: 'sa', s: 'b', o: 0.5 },
        b: { i: 'sb', s: 'l', o: 0.5 },
        shape: 'elbow',
        wp: [[200, 300]],
      }),
    );
    const points = resolveConnector(items, 'cn')?.points ?? [];
    expect(points[0]).toEqual({ x: 50, y: 60 });
    expect(points[1]?.x).toBeCloseTo(50);
    const last = points[points.length - 1];
    const before = points[points.length - 2];
    expect(before?.y).toBeCloseTo(last?.y ?? 0);
    expect((before?.x ?? 1000) < (last?.x ?? 0)).toBe(true);
  });

  it('keeps straight and curved routes unchanged', () => {
    const wp = [[200, 300]];
    const straight = resolveConnector(
      board(sa(), sb(), conn({ ...ends, shape: 'straight', wp })),
      'cn',
    );
    expect(straight?.points).toEqual([
      { x: 100, y: 30 },
      { x: 200, y: 300 },
      { x: 300, y: 70 },
    ]);
    const curved = resolveConnector(
      board(sa(), sb(), conn({ ...ends, shape: 'curved', wp })),
      'cn',
    );
    expect(curved?.route.curves.length).toBe(2);
  });
});
