import { describe, it, expect, vi } from 'vitest';
import { expandRect } from '../geometry/rect.ts';
import { visibleWorldRect } from '../geometry/viewport.ts';
import type { Viewport } from '../geometry/viewport.ts';
import { BoardIndex } from '../index-spatial/board-index.ts';
import { getItems } from '../model/doc.ts';
import { addItem } from '../model/items.ts';
import type { AddItemSpec } from '../model/items.ts';
import type { BoardItem } from '../model/types.ts';
import { makeBoardIndexOptions } from '../router/connector.ts';
import { id, makeStore, USER } from '../store/fixtures.ts';
import { makeItem } from '../testing/index.ts';
import { RecordingContext } from '../testing/recording-context.ts';
import { paintFixture } from './fixtures.ts';
import {
  exportBounds,
  exportItems,
  paintBoard,
  paintForExport,
  paintOrder,
  paintScene,
  shouldUseCanvasMode,
} from './paint-board.ts';
import { LIGHT_THEME } from './palette.ts';
import { BoardScene } from './scene.ts';

const size = { width: 1000, height: 800 };
const view = { x: 0, y: 0, zoom: 1 };

function sticky(id: string, z: string, x = 0, y = 0, g: [number, number] = [100, 100]) {
  return paintFixture(id, 'sticky', [x, y, g[0], g[1], 0, null], { z, text: id });
}

function conn(id: string, z: string, a: string, b: string) {
  return paintFixture(id, 'connector', [0, 0, 0, 0, 0, null], {
    z,
    c: { a: { i: a, s: 'r', o: 0.5 }, b: { i: b, s: 'l', o: 0.5 }, shape: 'straight', lb: id },
  });
}

describe('paintOrder / paintBoard', () => {
  it('paints frames first, then items and connectors by rank, ties by id', () => {
    const items = [
      sticky('s3', 'a3', 0, 0),
      paintFixture('f2', 'frame', [0, 0, 900, 700, 0, null], { z: 'a9' }),
      conn('c1', 'a2', 's1', 's3'),
      sticky('s1', 'a1', 300, 0),
      paintFixture('f1', 'frame', [0, 0, 900, 700, 0, null], { z: 'a5' }),
      sticky('s2', 'a1', 600, 0),
    ];
    expect(paintOrder(items).map((i) => i.id)).toEqual(['f1', 'f2', 's1', 's2', 'c1', 's3']);
    const painted: string[] = [];
    const ctx = new RecordingContext();
    paintBoard(ctx, items, view, size, {
      theme: LIGHT_THEME,
      onPaint: (id) => painted.push(id),
    });
    expect(painted).toEqual(['f1', 'f2', 's1', 's2', 'c1', 's3']);
    // the draw calls agree: sticky texts and the connector label appear in that order
    expect(ctx.texts()).toEqual(['s1', 's2', 'c1', 's3']);
  });

  it('applies the viewport transform and an optional background', () => {
    const ctx = new RecordingContext();
    paintBoard(ctx, [sticky('s', 'a0', 10, 10)], { x: 50, y: 20, zoom: 2 }, size, {
      theme: LIGHT_THEME,
      background: true,
    });
    const names = ctx.names();
    expect(names[0]).toBe('save');
    expect(names[1]).toBe('fillRect');
    expect(ctx.named('fillRect')[0]?.args).toEqual([0, 0, 1000, 800]);
    expect(ctx.named('translate')[0]?.args).toEqual([50, 20]);
    expect(ctx.named('scale')[0]?.args).toEqual([2, 2]);
  });

  it('paints only what intersects the visible rect', () => {
    const items = [
      sticky('near', 'a0', 100, 100),
      sticky('far', 'a1', 5000, 5000),
      paintFixture('c', 'connector', [0, 0, 0, 0, 0, null], {
        z: 'a2',
        c: { a: { x: 4000, y: 4000 }, b: { x: 4500, y: 4000 }, shape: 'straight' },
      }),
      sticky('behind', 'a3', -1500, 0),
    ];
    const painted: string[] = [];
    paintBoard(new RecordingContext(), items, view, size, {
      theme: LIGHT_THEME,
      onPaint: (id) => painted.push(id),
    });
    expect(painted).toEqual(['near']);
    // zooming out brings the far items into view
    const all: string[] = [];
    paintBoard(new RecordingContext(), items, { x: 0, y: 0, zoom: 0.1 }, size, {
      theme: LIGHT_THEME,
      onPaint: (id) => all.push(id),
    });
    expect(all).toEqual(['near', 'far', 'c']);
  });

  it('resolves frame children to world coordinates', () => {
    const frame = paintFixture('f', 'frame', [400, 300, 300, 300, 0, null]);
    const child = paintFixture('kid', 'sticky', [20, 30, 100, 100, 0, 'f'], { z: 'a1' });
    const ctx = new RecordingContext();
    paintBoard(ctx, [child, frame], view, size, { theme: LIGHT_THEME });
    const rects = ctx.named('rect').map((c) => c.args);
    expect(rects).toContainEqual([420, 330, 100, 100]);
  });

  it('uses flat shapes in level-of-detail mode', () => {
    const ctx = new RecordingContext();
    paintBoard(ctx, [sticky('s', 'a0'), conn('c', 'a1', 's', 's')], view, size, {
      theme: LIGHT_THEME,
      lod: true,
    });
    expect(ctx.named('fillText')).toHaveLength(0);
    expect(ctx.named('clip')).toHaveLength(0);
  });

  it('decides canvas mode by count and zoom (ADR-0100)', () => {
    expect(shouldUseCanvasMode(400, 1)).toBe(false);
    expect(shouldUseCanvasMode(401, 1)).toBe(true);
    expect(shouldUseCanvasMode(10, 0.3)).toBe(false);
    expect(shouldUseCanvasMode(10, 0.29)).toBe(true);
  });
});

describe('export', () => {
  const frame = paintFixture('f', 'frame', [100, 100, 400, 300, 0, null], { z: 'a0' });
  const inside = paintFixture('in', 'sticky', [10, 10, 100, 100, 0, 'f'], { z: 'a1', text: 'in' });
  const outside = sticky('out', 'a2', 1000, 1000, [50, 50]);
  const link = conn('link', 'a3', 'in', 'out');
  const items = [frame, inside, outside, link];

  it('covers every item plus padding by default', () => {
    expect(exportBounds(items)).toEqual({ x: 68, y: 68, w: 1014, h: 1014 });
  });

  it('covers a selection, a frame brings its children, padding is honoured', () => {
    expect(exportBounds(items, { ids: ['out'], padding: 0 })).toEqual({
      x: 1000,
      y: 1000,
      w: 50,
      h: 50,
    });
    expect(exportBounds(items, { ids: ['f'], padding: 10 })).toEqual({
      x: 90,
      y: 90,
      w: 420,
      h: 320,
    });
    expect(exportItems(items, ['f']).map((i) => i.id)).toEqual(['f', 'in']);
    expect(exportItems(items, ['in', 'out']).map((i) => i.id)).toEqual(['in', 'out', 'link']);
    expect(exportItems(items).map((i) => i.id)).toEqual(['f', 'in', 'out', 'link']);
    expect(exportBounds([], {})).toBeUndefined();
    expect(exportBounds(items, { ids: ['nope'] })).toBeUndefined();
  });

  it('paints scaled into the bounds, with or without a background', () => {
    const bounds = { x: 100, y: 100, w: 400, h: 300 };
    const opaque = new RecordingContext();
    paintForExport(opaque, [frame, inside], bounds, 2, { theme: LIGHT_THEME });
    expect(opaque.named('fillRect')[0]?.args).toEqual([0, 0, 800, 600]);
    expect(opaque.named('scale')[0]?.args).toEqual([2, 2]);
    expect(opaque.named('translate')[0]?.args).toEqual([-100, -100]);
    const clear = new RecordingContext();
    paintForExport(clear, [frame, inside], bounds, 2, { theme: LIGHT_THEME, transparent: true });
    expect(clear.named('fillRect')).toHaveLength(0);
    // everything passed in is painted, even outside the bounds, in rank order
    const all = new RecordingContext();
    paintForExport(all, items, bounds, 1, { theme: LIGHT_THEME, transparent: true });
    expect(all.texts()).toEqual(['in', 'out', 'link']);
  });

  it('resolves geometry against the complete board when only some items are exported', () => {
    // a selected child whose frame is excluded keeps its world position
    expect(exportBounds(items, { ids: ['in'], padding: 0 })).toEqual({
      x: 110,
      y: 110,
      w: 100,
      h: 100,
    });
    const childOnly = new RecordingContext();
    paintForExport(childOnly, exportItems(items, ['in']), { x: 0, y: 0, w: 1, h: 1 }, 1, {
      theme: LIGHT_THEME,
      board: items,
    });
    expect(childOnly.named('rect')[0]?.args).toEqual([110, 110, 100, 100]);
  });

  it('paints a selected connector whose endpoint items are excluded', () => {
    const moved = paintFixture('out', 'sticky', [700, 400, 50, 50, 0, null], { z: 'a2' });
    const board = [frame, inside, moved, link];
    const selected = exportItems(board, ['link']);
    expect(selected.map((i) => i.id)).toEqual(['link']);
    const bounds = exportBounds(board, { ids: ['link'], padding: 0 });
    expect(bounds).toEqual({ x: 210, y: 160, w: 490, h: 265 });
    const ctx = new RecordingContext();
    paintForExport(ctx, selected, { x: 0, y: 0, w: 1, h: 1 }, 1, {
      theme: LIGHT_THEME,
      transparent: true,
      board,
    });
    expect(ctx.named('moveTo')[0]?.args).toEqual([210, 160]);
    expect(ctx.named('lineTo')[0]?.args).toEqual([700, 425]);
  });
});

function populate(specs: readonly Partial<AddItemSpec>[]) {
  const made = makeStore();
  made.doc.transact(() => {
    for (const spec of specs) addItem(made.doc, makeItem({ by: USER, ...spec }));
  });
  return made;
}

function attached(a: string, b: string) {
  return {
    a: { i: id(a), s: 'r', o: 0.5 },
    b: { i: id(b), s: 'l', o: 0.5 },
    shape: 'straight',
    lb: `${a}-${b}`,
  };
}

const mixed: Partial<AddItemSpec>[] = [
  { id: id('F'), t: 'frame', g: [0, 0, 600, 400, 0, null], z: 'a0', text: 'Frame' },
  { id: id('K'), g: [20, 30, 100, 100, 0, id('F')], z: 'a1', text: 'kid' },
  { id: id('Above'), t: 'frame', g: [100, -70, 200, 60, 0, null], z: 'a0V', text: 'High' },
  { id: id('Rot'), g: [800, 500, 150, 80, 30, null], z: 'a2', text: 'rotated' },
  {
    id: id('Ink'),
    t: 'stroke',
    g: [300, 500, 200, 100, 0, null],
    z: 'a3',
    d: { pts: [0, 0, 50, 40, 100, 20, 200, 100] },
  },
  { id: id('Far'), g: [5000, 5000, 100, 100, 0, null], z: 'a4', text: 'far' },
  { id: id('Right'), g: [1200, 100, 100, 100, 0, null], z: 'a5', text: 'right' },
  { id: id('C1'), t: 'connector', g: [0, 0, 0, 0, 0, null], z: 'a6', c: attached('K', 'Rot') },
  { id: id('C2'), t: 'connector', g: [0, 0, 0, 0, 0, null], z: 'a7', c: attached('K', 'Far') },
  { id: id('C3'), t: 'connector', g: [0, 0, 0, 0, 0, null], z: 'a8', c: attached('K', 'Right') },
  {
    id: id('C4'),
    t: 'connector',
    g: [0, 0, 0, 0, 0, null],
    z: 'a9',
    c: { a: { x: 400, y: 700 }, b: { x: 700, y: 760 }, shape: 'straight' },
  },
];

function dim(item: BoardItem): BoardItem {
  return item.id.charCodeAt(0) % 2 === 0 ? { ...item, s: { ...item.s, opacity: 0.3 } } : item;
}

describe('paintScene', () => {
  const sizeBig = { width: 1000, height: 800 };
  const viewports: Viewport[] = [
    { x: 0, y: 0, zoom: 1 },
    { x: -900, y: -300, zoom: 1 },
    { x: 20, y: 90, zoom: 0.2 },
    { x: -300, y: -200, zoom: 2 },
  ];

  it('records the same calls as paintBoard over the full list', () => {
    const { store } = populate(mixed);
    const scene = new BoardScene(store);
    for (const viewport of viewports) {
      const expected = new RecordingContext();
      const expectedIds: string[] = [];
      paintBoard(expected, store.sortedItems(), viewport, sizeBig, {
        theme: LIGHT_THEME,
        background: true,
        lod: viewport.zoom < 0.5,
        onPaint: (paintedId) => expectedIds.push(paintedId),
      });
      const actual = new RecordingContext();
      const actualIds: string[] = [];
      paintScene(actual, scene, viewport, sizeBig, {
        theme: LIGHT_THEME,
        background: true,
        lod: viewport.zoom < 0.5,
        onPaint: (paintedId) => actualIds.push(paintedId),
      });
      expect(actualIds).toEqual(expectedIds);
      expect(actual.calls).toEqual(expected.calls);
    }
  });

  it('applies project to painted items only, equal to paintBoard over the projected list', () => {
    const { store } = populate(mixed);
    const scene = new BoardScene(store);
    for (const viewport of viewports) {
      const expected = new RecordingContext();
      paintBoard(expected, store.sortedItems().map(dim), viewport, sizeBig, {
        theme: LIGHT_THEME,
        background: true,
      });
      const projected: string[] = [];
      const painted: string[] = [];
      const actual = new RecordingContext();
      paintScene(actual, scene, viewport, sizeBig, {
        theme: LIGHT_THEME,
        background: true,
        project: (item) => {
          projected.push(item.id);
          return dim(item);
        },
        onPaint: (paintedId) => painted.push(paintedId),
      });
      expect(actual.calls).toEqual(expected.calls);
      expect(projected).toEqual(painted);
    }
  });

  it('paints in the new order after a z change', () => {
    const { doc, store } = populate([
      { id: id('s1'), g: [0, 0, 100, 100, 0, null], z: 'a1', text: 's1' },
      { id: id('s2'), g: [50, 50, 100, 100, 0, null], z: 'a2', text: 's2' },
    ]);
    const scene = new BoardScene(store);
    const order = (): string[] => {
      const out: string[] = [];
      paintScene(new RecordingContext(), scene, view, size, {
        theme: LIGHT_THEME,
        onPaint: (paintedId) => out.push(paintedId),
      });
      return out;
    };
    expect(order()).toEqual([id('s1'), id('s2')]);
    getItems(doc).get(id('s1'))?.set('z', 'a3');
    expect(order()).toEqual([id('s2'), id('s1')]);
  });

  it('pans a 5,000-item board through the index only', () => {
    const { doc, store } = makeStore();
    const columns = 100;
    doc.transact(() => {
      for (let n = 0; n < 5000; n += 1) {
        addItem(
          doc,
          makeItem({
            by: USER,
            id: id(`s${n}`),
            g: [(n % columns) * 150, Math.floor(n / columns) * 150, 100, 100, 0, null],
            z: 'a0',
            text: `n${n}`,
          }),
        );
      }
      for (let n = 0; n < 4900; n += 25) {
        addItem(
          doc,
          makeItem({
            by: USER,
            id: id(`c${n}`),
            t: 'connector',
            g: [0, 0, 0, 0, 0, null],
            z: 'a1',
            c: {
              a: { i: id(`s${n}`), s: 'r', o: 0.5 },
              b: { i: id(`s${n + 1}`), s: 'l', o: 0.5 },
              shape: 'straight',
            },
          }),
        );
      }
    });
    const scene = new BoardScene(store);
    const canvas = { width: 1500, height: 1200 };
    const options = {
      theme: LIGHT_THEME,
      lod: true,
      background: true,
    };
    store.setViewport({ x: -3000, y: -1500, zoom: 1 });
    paintScene(new RecordingContext(), scene, store.viewport, canvas, options);

    const sortedItems = vi.spyOn(store, 'sortedItems');
    store.setViewport({ x: -3160, y: -1580, zoom: 1 });
    const viewport = store.viewport;
    const reach = expandRect(
      expandRect(visibleWorldRect(viewport, canvas), 40 / viewport.zoom),
      8 / viewport.zoom + 1,
    );
    const reachable = new Set(store.index.search(reach).map((entry) => entry.id));
    const projected: string[] = [];
    const painted: string[] = [];
    paintScene(new RecordingContext(), scene, viewport, canvas, {
      ...options,
      project: (item) => {
        projected.push(item.id);
        return item;
      },
      onPaint: (paintedId) => painted.push(paintedId),
    });
    expect(sortedItems).not.toHaveBeenCalled();
    expect(painted.length).toBeGreaterThan(50);
    expect(painted.length).toBeLessThan(250);
    expect(projected).toHaveLength(painted.length);
    for (const projectedId of projected) expect(reachable.has(projectedId)).toBe(true);
  });

  it('matches paintBoard after a frame becomes unreadable', () => {
    const { doc, store } = populate([
      { id: id('F'), t: 'frame', g: [500, 500, 400, 300, 0, null], z: 'a0' },
      { id: id('K'), g: [20, 30, 100, 100, 0, id('F')], z: 'a1', text: 'kid' },
      { id: id('O'), g: [1200, 1200, 100, 100, 0, null], z: 'a2' },
      { id: id('C'), t: 'connector', g: [0, 0, 0, 0, 0, null], z: 'a3', c: attached('K', 'O') },
    ]);
    const scene = new BoardScene(store);
    const viewport = { x: 0, y: 0, zoom: 1 };
    paintScene(new RecordingContext(), scene, viewport, sizeBig, { theme: LIGHT_THEME });
    doc.transact(() => {
      getItems(doc).get(id('F'))?.set('t', 'mystery');
    });
    const fresh = new BoardIndex(doc, makeBoardIndexOptions());
    const everything = { x: -10_000, y: -10_000, w: 20_000, h: 20_000 };
    const byId = (a: { id: string }, b: { id: string }): number => a.id.localeCompare(b.id);
    expect(store.index.search(everything).sort(byId)).toEqual(fresh.search(everything).sort(byId));
    fresh.dispose();
    const expected = new RecordingContext();
    paintBoard(expected, store.sortedItems(), viewport, sizeBig, { theme: LIGHT_THEME });
    const actual = new RecordingContext();
    paintScene(actual, scene, viewport, sizeBig, { theme: LIGHT_THEME });
    expect(actual.calls).toEqual(expected.calls);
    expect(actual.named('fillText').length).toBeGreaterThan(0);
  });
});
