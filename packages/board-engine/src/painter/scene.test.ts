import { describe, expect, it, vi } from 'vitest';
import { addItem, setGeometry, setZ } from '../model/items.ts';
import { RouteCache } from '../router/route-cache.ts';
import { id, makeStore, must, USER } from '../store/fixtures.ts';
import { makeItem } from '../testing/index.ts';
import type { AddItemSpec } from '../model/items.ts';
import { BoardScene } from './scene.ts';

function populate(specs: readonly Partial<AddItemSpec>[]) {
  const made = makeStore();
  made.doc.transact(() => {
    for (const spec of specs) addItem(made.doc, makeItem({ by: USER, ...spec }));
  });
  return made;
}

const everything = { x: -10_000, y: -10_000, w: 20_000, h: 20_000 };

describe('BoardScene', () => {
  it('returns the store snapshot items, deduplicated, frames first then by (z, id)', () => {
    const { store } = populate([
      { id: id('s2'), g: [0, 0, 50, 50, 0, null], z: 'a2' },
      { id: id('s1'), g: [10, 10, 50, 50, 0, null], z: 'a1' },
      { id: id('f1'), t: 'frame', g: [0, 0, 400, 400, 0, null], z: 'a9' },
      { id: id('far'), g: [5000, 5000, 50, 50, 0, null], z: 'a0' },
    ]);
    const scene = new BoardScene(store);
    const found = scene.candidates({ x: -10, y: -10, w: 500, h: 500 });
    expect(found.map((item) => item.id)).toEqual([id('f1'), id('s1'), id('s2')]);
    for (const item of found) expect(item).toBe(store.items().get(item.id));
    expect(scene.items()).toBe(store.items());
    expect(scene.candidates(everything)).toHaveLength(4);
  });

  it('keeps the paint order cache until orderRevision changes', () => {
    const { doc, store } = populate([
      { id: id('s1'), g: [0, 0, 50, 50, 0, null], z: 'a1' },
      { id: id('s2'), g: [10, 10, 50, 50, 0, null], z: 'a2' },
      { id: id('s3'), g: [20, 20, 50, 50, 0, null], z: 'a3' },
    ]);
    const scene = new BoardScene(store);
    const ids = (): string[] => scene.candidates(everything).map((item) => item.id);
    expect(ids()).toEqual([id('s1'), id('s2'), id('s3')]);
    const spy = vi.spyOn(store, 'sortedItems');
    expect(ids()).toEqual([id('s1'), id('s2'), id('s3')]);
    // a geometry change does not touch the order, so no re-sort
    setGeometry(doc, id('s2'), [30, 30, 50, 50, 0, null]);
    expect(ids()).toEqual([id('s1'), id('s2'), id('s3')]);
    expect(spy).not.toHaveBeenCalled();
    // a z change does
    setZ(doc, id('s1'), 'a4');
    expect(ids()).toEqual([id('s2'), id('s3'), id('s1')]);
    expect(spy).toHaveBeenCalledTimes(1);
  });

  it('routes through the route cache and prunes it when the order changes', () => {
    const routes = new RouteCache();
    const prune = vi.spyOn(routes, 'prune');
    const { doc, store } = populate([
      { id: id('s1'), g: [0, 0, 50, 50, 0, null], z: 'a1' },
      { id: id('s2'), g: [300, 0, 50, 50, 0, null], z: 'a2' },
      {
        id: id('c1'),
        t: 'connector',
        g: [0, 0, 0, 0, 0, null],
        z: 'a3',
        c: {
          a: { i: id('s1'), s: 'r', o: 0.5 },
          b: { i: id('s2'), s: 'l', o: 0.5 },
          shape: 'straight',
        },
      },
    ]);
    const scene = new BoardScene(store, routes);
    const connector = must(store.item(id('c1')));
    const first = must(scene.route(connector));
    expect(scene.route(connector)).toBe(first);
    scene.candidates(everything);
    expect(prune).toHaveBeenCalledTimes(1);
    scene.candidates(everything);
    expect(prune).toHaveBeenCalledTimes(1);
    setZ(doc, id('s1'), 'a5');
    scene.candidates(everything);
    expect(prune).toHaveBeenCalledTimes(2);
  });
});
