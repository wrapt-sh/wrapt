import { describe, expect, it } from 'vitest';
import { validateItemData } from '../model/item-data.ts';
import {
  createConnector,
  createItem,
  setConnectorLabel,
  setConnectorWaypoints,
} from '../store/commands.ts';
import { countTransactions, makeStore, must } from '../store/fixtures.ts';
import type { BoardStore } from '../store/store.ts';
import type { BoardItem } from '../model/types.ts';
import { CONNECTOR_PRESETS } from './presets.ts';
import { DEFAULT_CONNECTOR_STYLE, applyConnectorStyle, styleOf } from './style.ts';

function bare(c: Record<string, unknown>, s: Record<string, unknown> = {}): BoardItem {
  return {
    id: 'cn',
    t: 'connector',
    g: [0, 0, 0, 0, 0, null],
    z: 'a0',
    lock: false,
    s,
    d: {},
    c,
    by: 'user:x',
    ts: 0,
    up: 0,
    pr: null,
    text: '',
  };
}

function twoConnectors(store: BoardStore): { a: string; b: string } {
  const p = must(createItem(store, 'sticky', { x: 0, y: 0, frame: null }));
  const q = must(createItem(store, 'sticky', { x: 400, y: 0, frame: null }));
  const a = must(createConnector(store, { i: p }, { i: q }));
  const b = must(createConnector(store, { i: q }, { x: 500, y: 300 }, 'curved'));
  store.gestureEnd();
  return { a, b };
}

describe('styleOf', () => {
  it('reads the defaults of a bare connector', () => {
    expect(styleOf(bare({ a: { x: 0, y: 0 }, b: { x: 1, y: 1 } }))).toEqual(
      DEFAULT_CONNECTOR_STYLE,
    );
    expect(DEFAULT_CONNECTOR_STYLE).toMatchObject({
      sw: 2,
      dash: 'solid',
      ah: 'none',
      bh: 'arrow',
      shape: 'elbow',
    });
  });

  it('reads stored keys and ignores invalid ones', () => {
    const item = bare(
      { a: {}, b: {}, shape: 'curved', ah: 'dot', bh: 'diamond' },
      { stroke: 'accent', sw: 4, dash: 'dashed' },
    );
    expect(styleOf(item)).toEqual({
      stroke: 'accent',
      sw: 4,
      dash: 'dashed',
      ah: 'dot',
      bh: 'diamond',
      shape: 'curved',
    });
    const odd = bare({ shape: 'zigzag', ah: 7 }, { sw: 'wide', dash: [6, 3] });
    expect(styleOf(odd)).toMatchObject({ sw: 2, dash: [6, 3], shape: 'elbow', ah: 'none' });
  });
});

describe('applyConnectorStyle', () => {
  it('sets only the given keys and leaves ends, waypoints and label alone', () => {
    const { store } = makeStore();
    const { a } = twoConnectors(store);
    setConnectorWaypoints(store, a, [{ x: 200, y: 120 }]);
    setConnectorLabel(store, a, 'depends');
    store.gestureEnd();
    const before = must(store.item(a));
    expect(applyConnectorStyle(store, [a], { stroke: 'danger', sw: 3 })).toEqual([a]);
    const after = must(store.item(a));
    expect(after.s).toMatchObject({ stroke: 'danger', sw: 3 });
    expect(after.c?.['a']).toEqual(before.c?.['a']);
    expect(after.c?.['b']).toEqual(before.c?.['b']);
    expect(after.c?.['wp']).toEqual([[200, 120]]);
    expect(after.c?.['lb']).toBe('depends');
    expect(after.c?.['shape']).toBe('elbow');
    expect(after.c?.['bh']).toBeUndefined();
  });

  it('writes heads and shape into c and dash into s; solid removes the dash', () => {
    const { store } = makeStore();
    const { a } = twoConnectors(store);
    applyConnectorStyle(store, [a], { dash: 'dashed', ah: 'dot', bh: 'none', shape: 'straight' });
    store.gestureEnd();
    expect(store.item(a)?.s['dash']).toBe('dashed');
    expect(store.item(a)?.c).toMatchObject({ ah: 'dot', bh: 'none', shape: 'straight' });
    applyConnectorStyle(store, [a], { dash: 'solid' });
    expect(store.item(a)?.s['dash']).toBeUndefined();
    applyConnectorStyle(store, [a], { dash: [8, 2] });
    expect(store.item(a)?.s['dash']).toEqual([8, 2]);
  });

  it('applies to many connectors as ONE undo step', () => {
    const { store, doc } = makeStore();
    const { a, b } = twoConnectors(store);
    const itemA = must(store.item(a));
    const itemB = must(store.item(b));
    const changed = countTransactions(doc, () => {
      expect(applyConnectorStyle(store, [a, b, a], { stroke: 'accent', bh: 'diamond' })).toEqual([
        a,
        b,
      ]);
    });
    expect(changed).toBe(1);
    store.gestureEnd();
    expect(store.item(b)?.c?.['bh']).toBe('diamond');
    expect(store.undo()).toBe(true);
    expect(store.item(a)?.s).toEqual(itemA.s);
    expect(store.item(b)?.s).toEqual(itemB.s);
    expect(store.item(a)?.c?.['bh']).toBe(itemA.c?.['bh']);
    expect(store.item(b)?.c?.['bh']).toBe(itemB.c?.['bh']);
  });

  it('skips non-connectors and missing ids, and does nothing for an empty style', () => {
    const { store, doc } = makeStore();
    const { a } = twoConnectors(store);
    const sticky = must(createItem(store, 'sticky', { x: 0, y: 500, frame: null }));
    expect(applyConnectorStyle(store, [sticky, 'nothing'], { sw: 3 })).toEqual([]);
    expect(countTransactions(doc, () => applyConnectorStyle(store, [a], {}))).toBe(0);
    expect(applyConnectorStyle(store, [a], { sw: 3 })).toEqual([a]);
  });

  it('refuses invalid values without writing', () => {
    const { store, doc } = makeStore();
    const { a } = twoConnectors(store);
    const bad = [
      { sw: 0 },
      { sw: 100 },
      { sw: Number.NaN },
      { shape: 'zigzag' },
      { ah: 'star' },
      { dash: 'wavy' },
    ] as const;
    for (const style of bad) {
      expect(
        countTransactions(doc, () => {
          expect(applyConnectorStyle(store, [a], style as never)).toEqual([]);
        }),
      ).toBe(0);
    }
  });
});

describe('presets', () => {
  it('has six built-in presets with unique ids and names', () => {
    expect(CONNECTOR_PRESETS).toHaveLength(6);
    expect(new Set(CONNECTOR_PRESETS.map((p) => p.id)).size).toBe(6);
    expect(new Set(CONNECTOR_PRESETS.map((p) => p.name)).size).toBe(6);
  });

  it('are valid against the item validators and apply cleanly', () => {
    const { store } = makeStore();
    const { a } = twoConnectors(store);
    for (const preset of CONNECTOR_PRESETS) {
      const s: Record<string, unknown> = { stroke: preset.style.stroke, sw: preset.style.sw };
      if (preset.style.dash !== 'solid') s['dash'] = preset.style.dash;
      expect(validateItemData('connector', s, {})).toEqual([]);
      expect(applyConnectorStyle(store, [a], preset.style)).toEqual([a]);
      expect(styleOf(must(store.item(a)))).toEqual(preset.style);
    }
  });
});
