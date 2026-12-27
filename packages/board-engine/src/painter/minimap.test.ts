import { describe, it, expect, vi } from 'vitest';
import { addItem, setGeometry } from '../model/items.ts';
import type { AddItemSpec } from '../model/items.ts';
import { makeStore, USER } from '../store/fixtures.ts';
import { makeItem } from '../testing/index.ts';
import { RecordingContext } from '../testing/recording-context.ts';
import { paintFixture } from './fixtures.ts';
import { DARK_THEME, LIGHT_THEME } from './palette.ts';
import {
  MinimapPainter,
  minimapPointToWorld,
  minimapTransform,
  paintMinimap,
  worldToMinimapPoint,
} from './minimap.ts';

const items = [
  paintFixture('a', 'sticky', [0, 0, 100, 100, 0, null], { s: { fill: 'green' } }),
  paintFixture('b', 'sticky', [900, 400, 100, 100, 0, null], { z: 'a1' }),
  paintFixture('f', 'frame', [0, 0, 300, 300, 0, null], { z: 'a2' }),
];
const size = { width: 208, height: 108 };

describe('minimap', () => {
  it('fits the content and the viewport with a margin and centres it', () => {
    const t = minimapTransform(items, { x: 0, y: 0, w: 500, h: 300 }, size);
    expect(t.scale).toBeCloseTo(200 / 1000);
    const corner = worldToMinimapPoint(t, { x: 0, y: 0 });
    expect(corner.x).toBeCloseTo(4);
    expect(corner.y).toBeCloseTo(4 + (100 - 500 * 0.2) / 2);
    const back = minimapPointToWorld(t, corner);
    expect(back.x).toBeCloseTo(0);
    expect(back.y).toBeCloseTo(0);
    // a viewport outside the content grows the mapped area
    const wide = minimapTransform(items, { x: -1000, y: 0, w: 500, h: 300 }, size);
    expect(wide.scale).toBeLessThan(t.scale);
  });

  it('draws frames first, items, then the viewport rectangle', () => {
    const ctx = new RecordingContext();
    const view = { x: 100, y: 50, w: 400, h: 200 };
    const t = paintMinimap(ctx, items, view, size);
    const rects = ctx.named('fillRect');
    // background, frame, item a, item b, viewport tint
    expect(rects).toHaveLength(5);
    expect(rects[0]?.args).toEqual([0, 0, 208, 108]);
    const frameBox = rects[1]?.args;
    expect(frameBox?.[2]).toBeCloseTo(300 * t.scale);
    expect(rects[2]?.state.fillStyle).toBe('#93d35a');
    const outline = ctx.named('strokeRect');
    expect(outline).toHaveLength(1);
    const corner = worldToMinimapPoint(t, { x: 100, y: 50 });
    expect(outline[0]?.args[0]).toBeCloseTo(corner.x);
    expect(outline[0]?.args[1]).toBeCloseTo(corner.y);
    expect(outline[0]?.args[2]).toBeCloseTo(400 * t.scale);
    expect(outline[0]?.args[3]).toBeCloseTo(200 * t.scale);
  });

  it('draws connectors as lines and handles an empty board', () => {
    const link = paintFixture('c', 'connector', [0, 0, 0, 0, 0, null], {
      z: 'a5',
      c: { a: { i: 'a', s: 'r', o: 0.5 }, b: { i: 'b', s: 'l', o: 0.5 }, shape: 'straight' },
    });
    const ctx = new RecordingContext();
    paintMinimap(ctx, [...items, link], { x: 0, y: 0, w: 100, h: 100 }, size);
    expect(ctx.named('stroke')).toHaveLength(1);
    const empty = new RecordingContext();
    const t = paintMinimap(empty, [], { x: 0, y: 0, w: 100, h: 100 }, size);
    expect(t.scale).toBeGreaterThan(0);
    expect(empty.named('strokeRect')).toHaveLength(1);
  });
});

const boxes: Partial<AddItemSpec>[] = [
  { id: 'a___________', g: [0, 0, 100, 100, 0, null], z: 'a0', s: { fill: 'green' } },
  { id: 'b___________', g: [900, 400, 100, 100, 0, null], z: 'a1' },
  { id: 'f___________', t: 'frame', g: [0, 0, 300, 300, 0, null], z: 'a2' },
];

function setup(specs: readonly Partial<AddItemSpec>[] = boxes) {
  const made = makeStore();
  made.doc.transact(() => {
    for (const spec of specs) addItem(made.doc, makeItem({ by: USER, ...spec }));
  });
  const layers: { ctx: RecordingContext; image: object; width: number; height: number }[] = [];
  const painter = new MinimapPainter((width, height) => {
    const layer = { ctx: new RecordingContext(), image: { layer: layers.length }, width, height };
    layers.push(layer);
    return layer;
  });
  return { ...made, layers, painter };
}

const view = { x: 100, y: 50, w: 400, h: 200 };

describe('MinimapPainter', () => {
  it('paints the marks into the layer, copies it and draws the viewport rectangle', () => {
    const { store, layers, painter } = setup();
    const target = new RecordingContext();
    const t = painter.paint(target, store, view, size);
    expect(layers).toHaveLength(1);
    const layer = layers[0];
    expect(layer?.width).toBe(208);
    expect(layer?.height).toBe(108);
    expect(layer?.ctx.named('fillRect')).toHaveLength(4);
    expect(target.names()).toEqual([
      'save',
      'setTransform',
      'drawImage',
      'restore',
      'save',
      'fillRect',
      'strokeRect',
      'restore',
    ]);
    expect(target.named('drawImage')[0]?.args).toEqual([layer?.image, 0, 0, 208, 108]);
    expect(t).toEqual(minimapTransform(store.sortedItems(), view, size));
  });

  it('pans inside the content with one drawImage and no layer work', () => {
    const { store, layers, painter } = setup();
    painter.paint(new RecordingContext(), store, view, size);
    const layerCalls = layers[0]?.ctx.calls.length ?? 0;
    const sorted = vi.spyOn(store, 'sortedItems');
    const target = new RecordingContext();
    const moved = { ...view, x: 200 };
    const t = painter.paint(target, store, moved, size);
    expect(layers[0]?.ctx.calls).toHaveLength(layerCalls);
    expect(layers).toHaveLength(1);
    expect(target.named('drawImage')).toHaveLength(1);
    const corner = worldToMinimapPoint(t, { x: 200, y: 50 });
    expect(target.named('strokeRect')[0]?.args[0]).toBeCloseTo(corner.x);
    expect(sorted).not.toHaveBeenCalled();
  });

  it('repaints the layer once for a document, theme or size change', () => {
    const { doc, store, layers, painter } = setup();
    painter.paint(new RecordingContext(), store, view, size, LIGHT_THEME);
    const first = layers[0]?.ctx;
    const count = (): number => first?.named('fillRect').length ?? 0;
    const base = count();
    painter.paint(new RecordingContext(), store, view, size, LIGHT_THEME);
    expect(count()).toBe(base);

    setGeometry(doc, 'b___________', [900, 420, 100, 100, 0, null]);
    painter.paint(new RecordingContext(), store, view, size, LIGHT_THEME);
    expect(count()).toBe(base * 2);

    painter.paint(new RecordingContext(), store, view, size, DARK_THEME);
    expect(count()).toBe(base * 3);
    painter.paint(new RecordingContext(), store, view, size, DARK_THEME);
    expect(count()).toBe(base * 3);

    painter.paint(new RecordingContext(), store, view, { width: 120, height: 80 }, DARK_THEME);
    expect(layers).toHaveLength(2);
    expect(layers[1]?.ctx.named('fillRect')).toHaveLength(base);
    expect(layers[1]?.width).toBe(120);
  });

  it('repaints from the cache when a pan leaves the content', () => {
    const { store, layers, painter } = setup();
    painter.paint(new RecordingContext(), store, view, size);
    const before = layers[0]?.ctx.calls.length ?? 0;
    const sorted = vi.spyOn(store, 'sortedItems');
    const target = new RecordingContext();
    const out = { x: -1500, y: 50, w: 400, h: 200 };
    const t = painter.paint(target, store, out, size);
    expect(layers[0]?.ctx.calls.length).toBeGreaterThan(before);
    expect(t).toEqual(minimapTransform(store.sortedItems(), out, size));
    sorted.mockClear();
    painter.paint(new RecordingContext(), store, out, size);
    expect(sorted).not.toHaveBeenCalled();
  });

  it('paints the same calls as paintMinimap', () => {
    const { store, layers, painter } = setup();
    const reference = new RecordingContext();
    paintMinimap(reference, store.sortedItems(), view, size);
    const target = new RecordingContext();
    painter.paint(target, store, view, size, LIGHT_THEME, 2);
    const layer = layers[0]?.ctx.calls ?? [];
    expect(layers[0]?.width).toBe(416);
    expect(layer.slice(0, 2).map((call) => call.name)).toEqual(['save', 'scale']);
    expect(layer[1]?.args).toEqual([2, 2]);
    expect(layer[layer.length - 1]?.name).toBe('restore');
    expect(layer.slice(2, -1)).toEqual(reference.calls.slice(1, -3));
    expect(target.calls.slice(-3, -1)).toEqual(reference.calls.slice(-3, -1));
  });

  it('paints directly without a layer or without setTransform', () => {
    const { store } = setup();
    const reference = new RecordingContext();
    paintMinimap(reference, store.sortedItems(), view, size);

    const none = new MinimapPainter(() => null);
    const direct = new RecordingContext();
    none.paint(direct, store, view, size);
    expect(direct.calls).toEqual(reference.calls);

    const bare = new MinimapPainter();
    const plain = new RecordingContext();
    bare.paint(plain, store, view, size);
    expect(plain.calls).toEqual(reference.calls);

    const { store: other, painter } = setup();
    const limited = new RecordingContext();
    Object.defineProperty(limited, 'setTransform', { value: undefined });
    painter.paint(limited, other, view, size);
    expect(limited.calls).toEqual(reference.calls);
  });

  it('copies in device pixels at a fractional pixel ratio', () => {
    const { store, layers, painter } = setup();
    const target = new RecordingContext();
    painter.paint(target, store, view, { width: 176, height: 116 }, LIGHT_THEME, 1.1);
    const layer = layers[0];
    expect(layer?.width).toBe(194);
    expect(layer?.height).toBe(128);
    expect(layer?.ctx.named('scale')[0]?.args).toEqual([1.1, 1.1]);
    expect(target.calls.slice(0, 4).map((call) => [call.name, call.args])).toEqual([
      ['save', []],
      ['setTransform', [1, 0, 0, 1, 0, 0]],
      ['drawImage', [layer?.image, 0, 0, 194, 128]],
      ['restore', []],
    ]);
    expect(target.names().slice(4)).toEqual(['save', 'fillRect', 'strokeRect', 'restore']);
  });
});
