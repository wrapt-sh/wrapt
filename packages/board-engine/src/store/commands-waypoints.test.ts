import { describe, expect, it } from 'vitest';
import {
  addWaypoint,
  createConnector,
  createItem,
  moveWaypoint,
  removeWaypoint,
  setConnectorLabel,
  setConnectorWaypoints,
} from './commands.ts';
import { countTransactions, makeStore, must } from './fixtures.ts';
import type { BoardStore } from './store.ts';

function setup(): { store: BoardStore; doc: ReturnType<typeof makeStore>['doc']; link: string } {
  const { store, doc } = makeStore();
  const a = must(createItem(store, 'sticky', { x: 0, y: 0, frame: null }));
  const b = must(createItem(store, 'sticky', { x: 400, y: 0, frame: null }));
  const link = must(createConnector(store, { i: a }, { i: b }));
  store.gestureEnd();
  return { store, doc, link };
}

const wp = (store: BoardStore, link: string): unknown => store.item(link)?.c?.['wp'];

describe('addWaypoint', () => {
  it('inserts at an index in ONE undo step', () => {
    const { store, doc, link } = setup();
    expect(countTransactions(doc, () => addWaypoint(store, link, 0, { x: 10, y: 20 }))).toBe(1);
    store.gestureEnd();
    expect(addWaypoint(store, link, 1, { x: 30, y: 40 })).toBe(true);
    store.gestureEnd();
    expect(addWaypoint(store, link, 1, { x: 20, y: 25 })).toBe(true);
    store.gestureEnd();
    expect(wp(store, link)).toEqual([
      [10, 20],
      [20, 25],
      [30, 40],
    ]);
    expect(store.undo()).toBe(true);
    expect(wp(store, link)).toEqual([
      [10, 20],
      [30, 40],
    ]);
  });

  it('refuses a bad index, a non-finite point, a non-connector and a missing id', () => {
    const { store, doc, link } = setup();
    expect(countTransactions(doc, () => addWaypoint(store, link, 1, { x: 1, y: 1 }))).toBe(0);
    expect(addWaypoint(store, link, -1, { x: 1, y: 1 })).toBe(false);
    expect(addWaypoint(store, link, 0.5, { x: 1, y: 1 })).toBe(false);
    expect(addWaypoint(store, link, 0, { x: Number.NaN, y: 1 })).toBe(false);
    expect(addWaypoint(store, 'nothing', 0, { x: 1, y: 1 })).toBe(false);
    const sticky = must(createItem(store, 'sticky', { x: 0, y: 300, frame: null }));
    expect(addWaypoint(store, sticky, 0, { x: 1, y: 1 })).toBe(false);
    expect(wp(store, link)).toBeUndefined();
  });

  it('keeps the label and ends', () => {
    const { store, link } = setup();
    setConnectorLabel(store, link, 'x');
    const ends = [store.item(link)?.c?.['a'], store.item(link)?.c?.['b']];
    addWaypoint(store, link, 0, { x: 5, y: 5 });
    expect(store.item(link)?.c?.['lb']).toBe('x');
    expect([store.item(link)?.c?.['a'], store.item(link)?.c?.['b']]).toEqual(ends);
  });
});

describe('moveWaypoint', () => {
  it('moves one waypoint in ONE undo step', () => {
    const { store, doc, link } = setup();
    setConnectorWaypoints(store, link, [
      { x: 10, y: 20 },
      { x: 30, y: 40 },
    ]);
    store.gestureEnd();
    expect(countTransactions(doc, () => moveWaypoint(store, link, 1, { x: 35, y: 45 }))).toBe(1);
    store.gestureEnd();
    expect(wp(store, link)).toEqual([
      [10, 20],
      [35, 45],
    ]);
    expect(store.undo()).toBe(true);
    expect(wp(store, link)).toEqual([
      [10, 20],
      [30, 40],
    ]);
  });

  it('refuses an index out of range or a non-finite point', () => {
    const { store, doc, link } = setup();
    setConnectorWaypoints(store, link, [{ x: 10, y: 20 }]);
    expect(countTransactions(doc, () => moveWaypoint(store, link, 1, { x: 1, y: 1 }))).toBe(0);
    expect(moveWaypoint(store, link, -1, { x: 1, y: 1 })).toBe(false);
    expect(moveWaypoint(store, link, 0, { x: 1, y: Infinity })).toBe(false);
    expect(wp(store, link)).toEqual([[10, 20]]);
  });
});

describe('removeWaypoint', () => {
  it('removes one waypoint in ONE undo step', () => {
    const { store, doc, link } = setup();
    setConnectorWaypoints(store, link, [
      { x: 10, y: 20 },
      { x: 30, y: 40 },
    ]);
    store.gestureEnd();
    expect(countTransactions(doc, () => removeWaypoint(store, link, 0))).toBe(1);
    store.gestureEnd();
    expect(wp(store, link)).toEqual([[30, 40]]);
    expect(store.undo()).toBe(true);
    expect(wp(store, link)).toEqual([
      [10, 20],
      [30, 40],
    ]);
  });

  it('removing the last waypoint restores automatic routing (no wp key)', () => {
    const { store, link } = setup();
    addWaypoint(store, link, 0, { x: 10, y: 20 });
    store.gestureEnd();
    expect(removeWaypoint(store, link, 0)).toBe(true);
    expect(Object.keys(store.item(link)?.c ?? {})).not.toContain('wp');
  });

  it('refuses an index out of range and a connector without waypoints', () => {
    const { store, doc, link } = setup();
    expect(countTransactions(doc, () => removeWaypoint(store, link, 0))).toBe(0);
    expect(removeWaypoint(store, link, 0)).toBe(false);
    expect(removeWaypoint(store, 'nothing', 0)).toBe(false);
  });
});
