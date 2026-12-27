import { describe, it, expect } from 'vitest';
import { addItem, setData, setGeometry } from '../model/items.ts';
import { makeItem } from '../testing/index.ts';
import { setConnectorEnds, setConnectorShape } from '../store/commands.ts';
import { id, makeStore, must, USER } from '../store/fixtures.ts';
import { resolveConnectorItem } from './connector.ts';
import { RouteCache } from './route-cache.ts';

function board() {
  const made = makeStore();
  const { doc } = made;
  const add = (overrides: Parameters<typeof makeItem>[0]): void => {
    addItem(doc, makeItem({ by: USER, ...overrides }));
  };
  add({ id: id('F'), t: 'frame', g: [100, 100, 400, 300, 0, null], z: 'a0' });
  add({ id: id('A'), g: [10, 10, 50, 50, 0, id('F')], z: 'a1' });
  add({ id: id('B'), g: [700, 100, 50, 50, 0, null], z: 'a2' });
  add({ id: id('OTHER'), g: [0, 900, 50, 50, 0, null], z: 'a3' });
  add({ id: id('C2'), g: [900, 900, 50, 50, 0, null], z: 'a3V' });
  add({
    id: id('AB'),
    t: 'connector',
    g: [0, 0, 0, 0, 0, null],
    z: 'a4',
    c: {
      a: { i: id('A'), s: 'r', o: 0.5 },
      b: { i: id('B'), s: 'l', o: 0.5 },
      shape: 'straight',
    },
  });
  return made;
}

describe('RouteCache', () => {
  it('returns the cached route while every dependency snapshot is the same', () => {
    const { store } = board();
    const cache = new RouteCache();
    const connector = must(store.item(id('AB')));
    const first = must(cache.get(connector, store.items()));
    expect(first).toEqual(resolveConnectorItem(connector, store.items()));
    expect(cache.get(connector, store.items())).toBe(first);
  });

  it('recomputes when an endpoint, its frame or the connector changes', () => {
    const { doc, store } = board();
    const cache = new RouteCache();
    let route = must(cache.get(must(store.item(id('AB'))), store.items()));

    setGeometry(doc, id('B'), [800, 100, 50, 50, 0, null]);
    let next = must(cache.get(must(store.item(id('AB'))), store.items()));
    expect(next).not.toBe(route);
    expect(next.end.point.x).toBe(800);
    route = next;

    setGeometry(doc, id('F'), [150, 100, 400, 300, 0, null]);
    next = must(cache.get(must(store.item(id('AB'))), store.items()));
    expect(next).not.toBe(route);
    expect(next.start.point.x).toBe(210);
    route = next;

    // editing the connector
    expect(setConnectorShape(store, id('AB'), 'curved')).toBe(true);
    next = must(cache.get(must(store.item(id('AB'))), store.items()));
    expect(next).not.toBe(route);
    expect(next.shape).toBe('curved');
  });

  it('recomputes when an end is re-attached and keeps the route for unrelated changes', () => {
    const { doc, store } = board();
    const cache = new RouteCache();
    const route = must(cache.get(must(store.item(id('AB'))), store.items()));
    setGeometry(doc, id('OTHER'), [0, 950, 50, 50, 0, null]);
    expect(cache.get(must(store.item(id('AB'))), store.items())).toBe(route);
    setData(doc, id('OTHER'), { note: 'typing here' });
    expect(cache.get(must(store.item(id('AB'))), store.items())).toBe(route);

    expect(setConnectorEnds(store, id('AB'), { b: { i: id('C2'), s: 'l', o: 0.5 } })).toBe(true);
    const next = must(cache.get(must(store.item(id('AB'))), store.items()));
    expect(next).not.toBe(route);
    expect(next.end.itemId).toBe(id('C2'));
  });

  it('prune drops entries of connectors that are gone and clear drops everything', () => {
    const { store } = board();
    const cache = new RouteCache();
    const connector = must(store.item(id('AB')));
    const first = must(cache.get(connector, store.items()));
    cache.prune(store.items());
    expect(cache.get(connector, store.items())).toBe(first);
    cache.prune(new Map());
    expect(cache.get(connector, store.items())).not.toBe(first);
    const again = must(cache.get(connector, store.items()));
    cache.clear();
    expect(cache.get(connector, store.items())).not.toBe(again);
  });

  it('gives undefined for a connector with an unplaceable end', () => {
    const { store } = board();
    const cache = new RouteCache();
    const free = {
      ...must(store.item(id('AB'))),
      id: id('LOOSE'),
      c: { a: { i: id('GONE'), s: 'r', o: 0.5 }, b: { x: 1, y: 2 }, shape: 'straight' },
    };
    expect(cache.get(free, store.items())).toBeUndefined();
    expect(cache.get(free, store.items())).toBeUndefined();
  });
});
