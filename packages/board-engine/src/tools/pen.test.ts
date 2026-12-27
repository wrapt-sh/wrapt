import { describe, expect, it } from 'vitest';
import { countTransactions } from '../store/fixtures.ts';
import { drag, key, must, pointer, rig } from './fixtures.ts';
import type { Rig } from './fixtures.ts';

function penRig(): Rig {
  const r = rig();
  r.c.setTool('pen');
  return r;
}

const VIA = [
  { x: 50, y: 10 },
  { x: 80, y: 40 },
];

describe('PenTool', () => {
  it('is selected by the P key', () => {
    const r = rig();
    const out = key(r, 'p');
    expect(out.effects).toEqual([{ type: 'tool-changed', tool: 'pen' }]);
    expect(r.c.tool).toBe('pen');
  });

  it('commits exactly one stroke item and one undo step per gesture', () => {
    const r = penRig();
    const count = countTransactions(r.doc, () => {
      drag(r, { x: 10, y: 10 }, { x: 110, y: 60 }, {}, VIA);
    });
    expect(count).toBe(1);
    const items = r.store.sortedItems();
    expect(items).toHaveLength(1);
    const stroke = must(items[0]);
    expect(stroke.t).toBe('stroke');
    expect(stroke.g).toEqual([10, 10, 100, 50, 0, null]);
    expect(stroke.d).toEqual({ pts: [0, 0, 40, 0, 70, 30, 100, 50], bw: 100, bh: 50 });
    expect(stroke.s).toEqual({ color: 'ink', width: 3 });
    expect(r.store.undo()).toBe(true);
    expect(r.store.sortedItems()).toHaveLength(0);
    expect(r.store.undo()).toBe(false);
  });

  it('shows the stroke while the pointer is down and reports the commit on release', () => {
    const r = penRig();
    const outputs = drag(r, { x: 10, y: 10 }, { x: 110, y: 60 }, {}, VIA);
    expect(outputs[0]?.preview?.stroke?.points).toEqual([{ x: 10, y: 10 }]);
    expect(outputs[1]?.preview?.stroke?.points).toHaveLength(2);
    expect(outputs[2]?.preview?.stroke?.points).toHaveLength(3);
    expect(outputs[outputs.length - 1]?.preview).toBeNull();
    expect(outputs.map((out) => out.committed)).toEqual([false, false, false, false, true]);
    expect(outputs.every((out) => out.cursor === 'crosshair')).toBe(true);
  });

  it('writes nothing while drawing', () => {
    const r = penRig();
    pointer(r, 'down', { x: 0, y: 0 });
    pointer(r, 'move', { x: 30, y: 30 });
    expect(r.store.sortedItems()).toHaveLength(0);
    expect(r.store.canUndo).toBe(false);
  });

  it('cancels with Escape: no item, no undo step, the pen stays selected', () => {
    const r = penRig();
    pointer(r, 'down', { x: 10, y: 10 });
    pointer(r, 'move', { x: 50, y: 40 });
    key(r, 'Escape');
    expect(r.store.sortedItems()).toHaveLength(0);
    expect(r.store.canUndo).toBe(false);
    expect(r.c.tool).toBe('pen');
    // The release that follows the cancelled gesture draws nothing.
    pointer(r, 'up', { x: 50, y: 40 });
    expect(r.store.sortedItems()).toHaveLength(0);
    // A second Escape leaves the tool.
    expect(key(r, 'Escape').effects).toEqual([{ type: 'tool-changed', tool: 'select' }]);
  });

  it('leaves a dot for a press without a move', () => {
    const r = penRig();
    drag(r, { x: 20, y: 30 }, { x: 20, y: 30 });
    const dot = must(r.store.sortedItems()[0]);
    expect(dot.g).toEqual([20, 30, 1, 1, 0, null]);
    expect(dot.d['pts']).toEqual([0, 0]);
  });

  it('ignores a press with another button', () => {
    const r = penRig();
    pointer(r, 'down', { x: 10, y: 10 }, { button: 2 });
    pointer(r, 'move', { x: 40, y: 40 }, { button: 2 });
    pointer(r, 'up', { x: 40, y: 40 }, { button: 2 });
    expect(r.store.sortedItems()).toHaveLength(0);
  });

  it('simplifies a long recording to at most 1000 points', () => {
    const r = penRig();
    const via = Array.from({ length: 3000 }, (_, index) => ({
      x: 10 + index,
      y: index % 2 === 0 ? 10 : 30,
    }));
    drag(r, { x: 10, y: 10 }, { x: 3010, y: 10 }, {}, via);
    const stroke = must(r.store.sortedItems()[0]);
    const pts = stroke.d['pts'] as number[];
    expect(pts.length).toBeLessThanOrEqual(2000);
    expect(pts.length).toBeGreaterThanOrEqual(4);
    expect(r.store.sortedItems()).toHaveLength(1);
  });

  it('draws a stroke per gesture, stays active and uses the pen style', () => {
    const r = penRig();
    r.c.setPenStyle({ color: 'red', width: 8 });
    expect(r.c.penStyle).toEqual({ color: 'red', width: 8 });
    drag(r, { x: 0, y: 0 }, { x: 100, y: 0 });
    drag(r, { x: 0, y: 50 }, { x: 100, y: 50 });
    const items = r.store.sortedItems();
    expect(items.map((item) => item.t)).toEqual(['stroke', 'stroke']);
    expect(items.every((item) => item.s['color'] === 'red' && item.s['width'] === 8)).toBe(true);
    expect(r.c.tool).toBe('pen');
    expect(r.store.selection).toEqual([]);
    // Each stroke is its own undo step.
    r.store.undo();
    expect(r.store.sortedItems()).toHaveLength(1);
  });

  it('clamps the pen width', () => {
    const r = penRig();
    r.c.setPenStyle({ width: 99 });
    expect(r.c.penStyle.width).toBe(24);
    r.c.setPenStyle({ width: 0 });
    expect(r.c.penStyle.width).toBe(1);
    expect(r.c.penStyle.color).toBe('ink');
  });
});
