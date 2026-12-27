import { moveItems, resolveConnectorItem, type BoardItem } from '@wrapt/board-engine';
import { describe, expect, it, vi } from 'vitest';
import { boardItem, itemId, makeBoardStore, type TestItem } from '../test-support';
import {
  connectorModel,
  connectorWidth,
  dashArray,
  directionInto,
  ghostedItems,
  headShape,
  insertionIndex,
  routePath,
  shapeOfConnector,
  waypointsOf,
} from './connector-ui';

/** Two stickies 200 px apart and a connector from the right of the first to the left of the second. */
function board(c: Record<string, unknown> = {}, extra: TestItem[] = []) {
  const store = makeBoardStore([
    { n: 1, x: 0, y: 0, w: 100, h: 100 },
    { n: 2, x: 300, y: 0, w: 100, h: 100 },
    {
      n: 3,
      t: 'connector',
      x: 0,
      y: 0,
      w: 0,
      h: 0,
      c: {
        a: { i: itemId(1), s: 'r', o: 0.5 },
        b: { i: itemId(2), s: 'l', o: 0.5 },
        shape: 'straight',
        ...c,
      },
    },
    ...extra,
  ]);
  const connector = store.item(itemId(3));
  if (!connector) throw new Error('connector missing');
  const resolved = resolveConnectorItem(connector, store.items());
  if (!resolved) throw new Error('connector not resolved');
  return { store, connector, resolved };
}

describe('connector drawing model (BD4 T1)', () => {
  it('draws a straight route as a line between the two attachment points', () => {
    const { resolved } = board();
    expect(routePath(resolved)).toBe('M100 50L300 50');
  });

  it('draws a curved route as cubic segments', () => {
    const { resolved } = board({ shape: 'curved' });
    expect(routePath(resolved)).toMatch(/^M[-\d. ]+(C[-\d. ]+)+$/);
  });

  it('gives an arrow at the end and none at the start by default', () => {
    const { connector, resolved } = board();
    const model = connectorModel(connector, resolved);
    expect(model.heads).toEqual([{ d: 'M292 54L300 50L292 46', filled: false, end: 'b' }]);
    expect(model.stroke).toBe('var(--fg-2)');
    expect(model.width).toBe(2);
    expect(model.dash).toBeUndefined();
    expect(model.label).toBe('');
  });

  it('draws a head at each end: ah at the start, bh at the end', () => {
    const { connector, resolved } = board({ ah: 'triangle', bh: 'dot' });
    const model = connectorModel(connector, resolved);
    expect(model.heads.map((head) => head.end).sort()).toEqual(['a', 'b']);
    const start = model.heads.find((head) => head.end === 'a');
    const end = model.heads.find((head) => head.end === 'b');
    // The start head points back out of the first item: its tip is the start of the route.
    expect(start?.filled).toBe(true);
    expect(start?.d).toBe('M108 46L100 50L108 54z');
    expect(end?.d).toBe('M292 50a4 4 0 1 0 8 0a4 4 0 1 0 -8 0z');
    const plain = board({ bh: 'none' });
    expect(connectorModel(plain.connector, plain.resolved).heads).toEqual([]);
  });

  it('shapes a triangle and a diamond head, filled', () => {
    const tip = { x: 300, y: 50 };
    const direction = { x: 1, y: 0 };
    expect(headShape('triangle', tip, direction, 8, 'b')).toEqual({
      d: 'M292 54L300 50L292 46z',
      filled: true,
      end: 'b',
    });
    expect(headShape('diamond', tip, direction, 8, 'b')).toEqual({
      d: 'M300 50L296 52.8L292 50L296 47.2z',
      filled: true,
      end: 'b',
    });
    expect(headShape('none', tip, direction, 8, 'b')).toBeUndefined();
  });

  it('puts the label at the middle of the route', () => {
    const { connector, resolved } = board({ lb: 'became' });
    const model = connectorModel(connector, resolved);
    expect(model.label).toBe('became');
    expect(model.labelAt).toEqual({ x: 200, y: 50 });
  });

  it('reads colour, width and dash from the style', () => {
    const { store } = board();
    const styled: BoardItem = {
      ...boardItem({ t: 'connector', id: itemId(9) }),
      s: { stroke: 'bad', sw: 4, dash: 'dashed' },
    };
    const connector = store.item(itemId(3));
    if (!connector) throw new Error('missing');
    const resolved = resolveConnectorItem(connector, store.items());
    if (!resolved) throw new Error('unresolved');
    const model = connectorModel(styled, resolved);
    expect(model.stroke).toBe('var(--bad)');
    expect(model.width).toBe(4);
    expect(model.dash).toBe('20 14');
    expect(connectorWidth(styled)).toBe(4);
    expect(connectorWidth(boardItem({ t: 'connector', s: { sw: -1 } }))).toBe(2);
  });

  it('maps dash names and lists to a dasharray', () => {
    const item = (dash: unknown) => boardItem({ t: 'connector', s: { dash } });
    expect(dashArray(item('dashed'), 2)).toBe('12 8');
    expect(dashArray(item('dotted'), 2)).toBe('2 6');
    expect(dashArray(item('solid'), 2)).toBeUndefined();
    expect(dashArray(item([4, 2]), 2)).toBe('4 2');
    expect(dashArray(item(undefined), 2)).toBeUndefined();
  });

  it('changes its key when an attached item moves, though the connector itself did not change', () => {
    const { store, connector, resolved } = board();
    const before = connectorModel(connector, resolved);
    moveItems(store, [itemId(2)], 0, 100);
    const after = store.item(itemId(3));
    if (!after) throw new Error('missing');
    const moved = resolveConnectorItem(after, store.items());
    if (!moved) throw new Error('unresolved');
    expect(after.c).toEqual(connector.c);
    expect(connectorModel(after, moved).key).not.toBe(before.key);
    expect(connectorModel(connector, resolved).key).toBe(before.key);
  });

  it('knows the direction into each end of a route, skipping repeated points', () => {
    const points = [
      { x: 0, y: 0 },
      { x: 0, y: 0 },
      { x: 10, y: 0 },
    ];
    expect(directionInto(points, true)).toEqual({ x: 1, y: 0 });
    expect(directionInto(points, false)).toEqual({ x: -1, y: 0 });
    expect(directionInto([{ x: 1, y: 1 }], true)).toBeUndefined();
  });

  it('reads the shape (elbow unless said otherwise) and the waypoints', () => {
    expect(shapeOfConnector(board().connector)).toBe('straight');
    expect(shapeOfConnector(board({ shape: 'curved' }).connector)).toBe('curved');
    const bare = makeBoardStore([
      {
        n: 1,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 0, y: 0 }, b: { x: 10, y: 10 } },
      },
    ]).item(itemId(1));
    expect(bare && shapeOfConnector(bare)).toBe('elbow');
    expect(waypointsOf(board().connector)).toEqual([]);
    expect(waypointsOf(board({ wp: [[150, 20]] }).connector)).toEqual([{ x: 150, y: 20 }]);
  });
});

describe('connectors follow ghosts (BD4 T1 b)', () => {
  it('routes against the dragged rectangle without touching the item', () => {
    const { store, connector } = board();
    const ghosts = new Map([[itemId(2), { rect: { x: 300, y: 200, w: 100, h: 100, r: 0 } }]]);
    const geometry = ghostedItems(store.items(), ghosts);
    const routed = resolveConnectorItem(connector, geometry);
    expect(routed?.end.point).toEqual({ x: 300, y: 250 });
    // The document and the item snapshot are as they were.
    expect(store.item(itemId(2))?.g).toEqual([300, 0, 100, 100, 0, null]);
    expect(ghostedItems(store.items(), new Map())).toBe(store.items());
  });
});

describe('where a new bend goes', () => {
  const start = { x: 0, y: 0 };
  const end = { x: 100, y: 0 };
  it('is the first place with no waypoints', () => {
    expect(insertionIndex(start, [], end, { x: 50, y: 10 })).toBe(0);
  });
  it('follows the segment of the chain nearest the handle', () => {
    const waypoints = [{ x: 50, y: 50 }];
    expect(insertionIndex(start, waypoints, end, { x: 20, y: 20 })).toBe(0);
    expect(insertionIndex(start, waypoints, end, { x: 80, y: 30 })).toBe(1);
  });
});

describe('ghostedItems as an overlay (F14)', () => {
  const ghostRect = { x: 300, y: 200, w: 100, h: 100, r: 0 };

  function big() {
    const base = new Map<string, BoardItem>();
    for (let n = 1; n <= 1000; n += 1) {
      base.set(itemId(n), boardItem({ t: 'sticky', id: itemId(n), g: [n, 0, 100, 100, 0, null] }));
    }
    return base;
  }

  it('does not iterate the base map at construction', () => {
    const base = big();
    const spies = [
      vi.spyOn(base, 'forEach'),
      vi.spyOn(base, 'entries'),
      vi.spyOn(base, 'keys'),
      vi.spyOn(base, 'values'),
      vi.spyOn(base, Symbol.iterator),
    ];
    ghostedItems(base, new Map([[itemId(5), { rect: ghostRect }]]));
    for (const spy of spies) expect(spy).not.toHaveBeenCalled();
  });

  it('answers the ghost with the dragged geometry and the others with the same object', () => {
    const base = big();
    const geometry = ghostedItems(base, new Map([[itemId(5), { rect: ghostRect }]]));
    expect(geometry.get(itemId(5))?.g).toEqual([300, 200, 100, 100, 0, null]);
    expect(geometry.get(itemId(6))).toBe(base.get(itemId(6)));
    expect(geometry.has(itemId(5))).toBe(true);
    expect(geometry.has('missing')).toBe(false);
    expect(geometry.size).toBe(1000);
    expect(base.get(itemId(5))?.g).toEqual([5, 0, 100, 100, 0, null]);
    expect(Array.from(geometry.values()).find((item) => item.id === itemId(5))?.g[0]).toBe(300);
    expect(Array.from(geometry.keys())).toHaveLength(1000);
  });

  it('ignores a ghost whose item is not in the base map', () => {
    const base = big();
    const geometry = ghostedItems(base, new Map([['missing', { rect: ghostRect }]]));
    expect(geometry.has('missing')).toBe(false);
    expect(geometry.size).toBe(1000);
  });

  it('routes a connector like a copied map with the override', () => {
    const { store, connector } = board();
    const ghosts = new Map([[itemId(2), { rect: ghostRect }]]);
    const copied = new Map(store.items());
    const moved = store.item(itemId(2));
    if (!moved) throw new Error('item missing');
    copied.set(itemId(2), { ...moved, g: [300, 200, 100, 100, 0, null] });
    const viaOverlay = resolveConnectorItem(connector, ghostedItems(store.items(), ghosts));
    const viaCopy = resolveConnectorItem(connector, copied);
    expect(viaOverlay).toEqual(viaCopy);
    expect(viaOverlay?.end.point).toEqual({ x: 300, y: 250 });
  });
});
