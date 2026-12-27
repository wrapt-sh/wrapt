import {
  deleteSelection,
  moveItems,
  paintOrder,
  resizeItem,
  resolveConnectorItem,
} from '@wrapt/board-engine';
import { RecordingContext } from '@wrapt/board-engine/testing';
import { act, render } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ItemLayer } from '../ItemLayer';
import { LodCanvas } from '../LodCanvas';
import { fakeUi, itemId, makeBoardStore, pointerAt, type TestItem } from '../test-support';
import { computeVisible } from '../visible';
import { routePath } from './connector-ui';

const SIZE = { width: 1000, height: 600 };

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

const attach = (from: number, fromSide: string, to: number, toSide: string) => ({
  a: { i: itemId(from), s: fromSide, o: 0.5 },
  b: { i: itemId(to), s: toSide, o: 0.5 },
});

/** sticky 1, connector 2, sticky 3, connector 4: the connectors sit between the stickies in rank. */
function stack(): TestItem[] {
  return [
    { n: 1, x: 0, y: 0, w: 100, h: 100, text: 'one' },
    {
      n: 2,
      t: 'connector',
      x: 0,
      y: 0,
      w: 0,
      h: 0,
      c: { ...attach(1, 'r', 3, 'l'), shape: 'straight', lb: 'became' },
    },
    { n: 3, x: 300, y: 0, w: 100, h: 100, text: 'three' },
    {
      n: 4,
      t: 'connector',
      x: 0,
      y: 0,
      w: 0,
      h: 0,
      c: { ...attach(1, 'b', 3, 'b'), shape: 'elbow' },
    },
  ];
}

function mount(items: TestItem[] = stack()) {
  const store = makeBoardStore(items);
  const ui = fakeUi(store);
  const view = render(<ItemLayer ui={ui} ids={computeVisible(store, SIZE).ids} />);
  return { store, ui, ...view };
}

const order = (container: HTMLElement): string[] =>
  [...container.querySelectorAll('[data-bi]')].map((el) => el.getAttribute('data-bi') ?? '');
const pathOf = (container: HTMLElement, id: string): string | null =>
  container.querySelector(`[data-bi="${id}"] .bc-line`)?.getAttribute('d') ?? null;

describe('the connector layer (BD4 T1 a)', () => {
  it('draws one SVG per connector with its line, hit area and arrowhead', () => {
    const { container } = mount();
    const svgs = container.querySelectorAll('svg[data-slot="connector"]');
    expect(svgs).toHaveLength(2);
    for (const svg of svgs) {
      expect(svg.querySelector('.bc-line')).not.toBeNull();
      expect(svg.querySelector('.bc-hit')).not.toBeNull();
      expect(svg.querySelectorAll('.bc-head')).toHaveLength(1);
      expect(svg.querySelectorAll('[data-bi]')).toHaveLength(1);
    }
    expect(pathOf(container, itemId(2))).toBe('M100 50L300 50');
  });

  it('puts each connector in the item layer at its rank, as the painter orders them', () => {
    const { container, store } = mount();
    expect(order(container)).toEqual([itemId(1), itemId(2), itemId(3), itemId(4)]);
    expect(order(container)).toEqual(paintOrder(store.sortedItems()).map((item) => item.id));
    // Each connector's SVG is a direct child of the layer, between the items, never one shared box.
    const layer = container.firstElementChild?.parentElement;
    const children = [...(layer?.children ?? [])].map(
      (el) => el.querySelector('[data-bi]')?.getAttribute('data-bi') ?? el.getAttribute('data-bi'),
    );
    expect(children).toEqual([itemId(1), itemId(2), itemId(3), itemId(4)]);
  });

  it('draws a head at each end and a label chip at the middle of the route', () => {
    const { container, store } = mount([
      { n: 1, x: 0, y: 0, w: 100, h: 100 },
      { n: 2, x: 300, y: 0, w: 100, h: 100 },
      {
        n: 3,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { ...attach(1, 'r', 2, 'l'), shape: 'straight', ah: 'arrow', bh: 'triangle', lb: 'yes' },
      },
    ]);
    expect(container.querySelectorAll('.bc-head')).toHaveLength(2);
    const chip = container.querySelector('[data-slot="connector-label"]');
    expect(chip?.getAttribute('transform')).toBe('translate(200 50)');
    expect(chip?.querySelector('.bc-lb')).not.toBeNull();
    expect(chip?.querySelector('.bc-lt')?.textContent).toBe('yes');
    expect(store.item(itemId(3))?.c?.['lb']).toBe('yes');
  });

  it('marks the selected connector and hides the chip while its label is edited', () => {
    const { container, store, ui } = mount();
    expect(container.querySelector('.bc.sel')).toBeNull();
    act(() => {
      store.select([itemId(2)]);
    });
    const group = container.querySelector(`[data-bi="${itemId(2)}"]`);
    expect(group?.classList.contains('sel')).toBe(true);
    expect(group?.getAttribute('data-selected')).toBe('true');
    expect(group?.querySelector('.bc-line')?.getAttribute('stroke')).toBe('var(--accent)');
    expect(group?.querySelector('.bc-lt')?.textContent).toBe('became');
    act(() => {
      ui.startEditing(itemId(2));
    });
    expect(container.querySelector(`[data-bi="${itemId(2)}"] .bc-lt`)).toBeNull();
  });

  it('draws the style of the connector: colour, width, dash', () => {
    const { container } = mount([
      { n: 1, x: 0, y: 0, w: 100, h: 100 },
      { n: 2, x: 300, y: 0, w: 100, h: 100 },
      {
        n: 3,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { ...attach(1, 'r', 2, 'l'), shape: 'straight' },
        s: { stroke: 'good', sw: 4, dash: 'dotted' },
      },
    ]);
    const line = container.querySelector('.bc-line');
    expect(line?.getAttribute('stroke')).toBe('var(--good)');
    expect(line?.getAttribute('stroke-width')).toBe('4');
    expect(line?.getAttribute('stroke-dasharray')).toBe('4 10');
  });
});

describe('connectors follow what they are attached to (BD4 T1 b)', () => {
  it('follows the engine ghost of a dragged item and writes nothing', () => {
    const { container, store, ui } = mount();
    const before = pathOf(container, itemId(2));
    act(() => {
      ui.preview.set({
        ghosts: [{ id: itemId(3), rect: { x: 300, y: 200, w: 100, h: 100 }, rotation: 0 }],
        guides: [],
        marquee: null,
        connectorPreview: null,
        handles: [],
      });
    });
    expect(pathOf(container, itemId(2))).toBe('M100 50L300 250');
    expect(pathOf(container, itemId(2))).not.toBe(before);
    expect(store.item(itemId(3))?.g).toEqual([300, 0, 100, 100, 0, null]);
    expect(store.canUndo).toBe(false);
    act(() => {
      ui.preview.set(null);
    });
    expect(pathOf(container, itemId(2))).toBe(before);
  });

  it('follows a drag of the item with the pointer, and stays attached', () => {
    const { container, store, ui } = mount();
    act(() => {
      ui.pointer(pointerAt('down', { x: 350, y: 50 }));
      ui.pointer(pointerAt('move', { x: 350, y: 120 }));
      ui.pointer(pointerAt('move', { x: 350, y: 150 }));
    });
    const during = pathOf(container, itemId(2));
    expect(during).not.toBe('M100 50L300 50');
    expect(store.item(itemId(3))?.g[1]).toBe(0);
    act(() => {
      ui.pointer(pointerAt('up', { x: 350, y: 150 }));
    });
    const moved = store.item(itemId(3));
    expect(moved?.g[1]).toBeGreaterThan(0);
    const connector = store.item(itemId(2));
    if (!connector) throw new Error('connector missing');
    const resolved = resolveConnectorItem(connector, store.items());
    expect(resolved).toBeDefined();
    expect(pathOf(container, itemId(2))).toBe(resolved ? routePath(resolved) : '');
    expect(connector.c?.['b']).toMatchObject({ i: itemId(3) });
  });

  it('follows a resize of the item', () => {
    const { container, store } = mount();
    act(() => {
      resizeItem(store, itemId(3), { x: 300, y: 0, w: 100, h: 200 });
    });
    expect(pathOf(container, itemId(2))).toBe('M100 50L300 100');
  });

  it('follows the frame an item is in when the frame moves', () => {
    const { container, store } = mount([
      { n: 1, x: 0, y: 0, w: 100, h: 100 },
      { n: 2, t: 'frame', x: 250, y: 0, w: 300, h: 300 },
      { n: 3, x: 50, y: 0, w: 100, h: 100, parent: 2 },
      {
        n: 4,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { ...attach(1, 'r', 3, 'l'), shape: 'straight' },
      },
    ]);
    expect(pathOf(container, itemId(4))).toBe('M100 50L300 50');
    act(() => {
      moveItems(store, [itemId(2)], 0, 100);
    });
    expect(pathOf(container, itemId(4))).toBe('M100 50L300 150');
  });
});

describe('deleting (BD4 T1 h)', () => {
  it('removes the connector with Delete', () => {
    const { store, ui } = mount();
    act(() => {
      store.select([itemId(2)]);
      ui.key({ type: 'down', key: 'Delete', shift: false, alt: false, meta: false });
    });
    expect(store.item(itemId(2))).toBeUndefined();
    expect(store.item(itemId(1))).toBeDefined();
    expect(store.item(itemId(4))).toBeDefined();
    store.undo();
    expect(store.item(itemId(2))).toBeDefined();
  });

  it('leaves the connectors of a deleted sticky with a free end at its last position', () => {
    const { store, container } = mount();
    act(() => {
      store.select([itemId(3)]);
      deleteSelection(store);
    });
    expect(store.item(itemId(3))).toBeUndefined();
    const connector = store.item(itemId(2));
    expect(connector?.c?.['b']).toMatchObject({ x: 300, y: 50 });
    expect(connector?.c?.['b']).not.toHaveProperty('i');
    expect(connector?.c?.['a']).toMatchObject({ i: itemId(1) });
    // It is still drawn, ending where the sticky was.
    expect(pathOf(container, itemId(2))).toBe('M100 50L300 50');
  });
});

describe('a viewer cannot edit connectors (BD4 T1 j)', () => {
  it('ignores Delete and drags of the end handle', () => {
    const store = makeBoardStore(stack());
    const ui = fakeUi(store, {}, true);
    store.select([itemId(2)]);
    ui.key({ type: 'down', key: 'Delete', shift: false, alt: false, meta: false });
    ui.pointer(pointerAt('down', { x: 300, y: 50 }));
    ui.pointer(pointerAt('move', { x: 700, y: 400 }));
    ui.pointer(pointerAt('up', { x: 700, y: 400 }));
    expect(store.item(itemId(2))?.c?.['b']).toMatchObject({ i: itemId(3) });
    ui.setTool('connector');
    expect(ui.state.get().tool).toBe('hand');
  });
});

describe('hit order follows the draw order (BD4 T1 i)', () => {
  const wire = (above: boolean): TestItem[] => {
    const sticky: TestItem = { n: above ? 2 : 1, x: 0, y: 0, w: 100, h: 100 };
    const connector: TestItem = {
      n: above ? 1 : 2,
      t: 'connector',
      x: 0,
      y: 0,
      w: 0,
      h: 0,
      c: { a: { x: -100, y: 50 }, b: { x: 200, y: 50 }, shape: 'straight' },
    };
    // The earlier entry has the lower rank.
    return above ? [connector, sticky] : [sticky, connector];
  };

  it('selects the connector over an item ranked below it', () => {
    const store = makeBoardStore(wire(false));
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 50, y: 50 }));
    ui.pointer(pointerAt('up', { x: 50, y: 50 }));
    expect(store.selection).toEqual([itemId(2)]);
    expect(store.item(itemId(2))?.t).toBe('connector');
  });

  it('selects the item ranked above the connector, where it covers the line', () => {
    const store = makeBoardStore(wire(true));
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 50, y: 50 }));
    ui.pointer(pointerAt('up', { x: 50, y: 50 }));
    expect(store.selection).toEqual([itemId(2)]);
    expect(store.item(itemId(2))?.t).toBe('sticky');
    // Off the sticky the line is the target.
    ui.pointer(pointerAt('down', { x: 160, y: 50 }));
    ui.pointer(pointerAt('up', { x: 160, y: 50 }));
    expect(store.selection).toEqual([itemId(1)]);
  });

  it('agrees with the drawing: the topmost hit is the last drawn', () => {
    for (const above of [true, false]) {
      const store = makeBoardStore(wire(above));
      const drawn = paintOrder(store.sortedItems()).map((item) => item.id);
      const hits = store.index.hitTestAll({ x: 50, y: 50 }, { tolerance: 4 });
      expect(hits).toEqual([...drawn].reverse());
      const { container } = render(
        <ItemLayer ui={fakeUi(store)} ids={computeVisible(store, SIZE).ids} />,
      );
      expect(order(container)).toEqual(drawn);
      container.remove();
    }
  });

  it('picks a line within a few pixels and nothing farther', () => {
    const store = makeBoardStore([
      {
        n: 1,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 0, y: 200 }, b: { x: 400, y: 200 }, shape: 'straight' },
      },
    ]);
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 200, y: 203 }));
    ui.pointer(pointerAt('up', { x: 200, y: 203 }));
    expect(store.selection).toEqual([itemId(1)]);
    store.clearSelection();
    ui.pointer(pointerAt('down', { x: 200, y: 215 }));
    ui.pointer(pointerAt('up', { x: 200, y: 215 }));
    expect(store.selection).toEqual([]);
  });
});

describe('canvas mode paints connectors (BD4 T1 k)', () => {
  it('paints the line of a connector through the engine painter', () => {
    const store = makeBoardStore([
      {
        n: 1,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: { a: { x: 10, y: 20 }, b: { x: 310, y: 20 }, shape: 'straight' },
      },
    ]);
    // The canvas element sets its transform first; the engine's recording context has no such call.
    const ctx = Object.assign(new RecordingContext(), { setTransform: vi.fn() });
    vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation(() => ctx as never);
    vi.stubGlobal('requestAnimationFrame', (callback: FrameRequestCallback) => {
      callback(0);
      return 1;
    });
    vi.stubGlobal('cancelAnimationFrame', () => undefined);
    render(<LodCanvas store={store} size={SIZE} />);
    expect(ctx.named('moveTo').some((call) => call.args[0] === 10 && call.args[1] === 20)).toBe(
      true,
    );
    expect(ctx.named('lineTo').some((call) => call.args[0] === 310 && call.args[1] === 20)).toBe(
      true,
    );
    expect(ctx.named('stroke').length).toBeGreaterThan(0);
  });
});
