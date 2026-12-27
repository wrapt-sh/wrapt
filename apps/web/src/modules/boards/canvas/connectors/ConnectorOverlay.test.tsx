import { connectorLabel, getMeta } from '@wrapt/board-engine';
import { act, fireEvent, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore, pointerAt, type TestItem } from '../test-support';
import { ConnectorOverlay } from './ConnectorOverlay';

beforeAll(() => {
  // jsdom may lack PointerEvent; the overlay reads clientX, clientY, pointerId and button.
  if (typeof window.PointerEvent === 'undefined') {
    class TestPointerEvent extends MouseEvent {
      pointerId: number;
      pointerType: string;
      constructor(type: string, init: PointerEventInit = {}) {
        super(type, init);
        this.pointerId = init.pointerId ?? 1;
        this.pointerType = init.pointerType ?? 'mouse';
      }
    }
    Object.defineProperty(window, 'PointerEvent', { value: TestPointerEvent });
  }
});

beforeEach(() => {
  vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockReturnValue({
    x: 0,
    y: 0,
    left: 0,
    top: 0,
    right: 1000,
    bottom: 600,
    width: 1000,
    height: 600,
    toJSON: () => ({}),
  });
});
afterEach(() => {
  vi.restoreAllMocks();
});

const two: TestItem[] = [
  { n: 1, x: 0, y: 0, w: 100, h: 100, text: 'one' },
  { n: 2, x: 300, y: 0, w: 100, h: 100, text: 'two' },
];
const wire: TestItem = {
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
    lb: 'became',
  },
};

function mount(items: TestItem[], selected: number | undefined, readOnly = false) {
  const store = makeBoardStore(items);
  const ui = fakeUi(store, {}, readOnly);
  if (selected !== undefined) store.select([itemId(selected)]);
  const view = render(<ConnectorOverlay ui={ui} />);
  return { store, ui, ...view };
}

type PointerStep = 'pointerDown' | 'pointerMove' | 'pointerUp';

const at = (type: PointerStep, el: Element, x: number, y: number): void => {
  fireEvent[type](el, { clientX: x, clientY: y, button: 0, pointerId: 1, pointerType: 'mouse' });
};

const dot = (side: string): HTMLElement => {
  const found = document.querySelector<HTMLElement>(
    `[data-slot="connection-dot"][data-side="${side}"]`,
  );
  if (!found) throw new Error(`no ${side} dot`);
  return found;
};

describe('connection dots (BD4 T1 d)', () => {
  it('shows the four dots of the selected item, on the middle of each side', () => {
    mount(two, 1);
    expect(document.querySelectorAll('[data-slot="connection-dot"]')).toHaveLength(4);
    expect(dot('r').style.left).toBe('94px');
    expect(dot('r').style.top).toBe('44px');
    expect(dot('t').style.left).toBe('44px');
    expect(dot('t').style.top).toBe('-6px');
    expect(dot('r')).toHaveAttribute('data-bd-ui');
  });

  const dotCount = (): number => document.querySelectorAll('[data-slot="connection-dot"]').length;

  it.each<[string, TestItem[], number | undefined, boolean]>([
    ['no selection', two, undefined, false],
    ['a connector', [...two, wire], 3, false],
    ['a frame', [{ n: 1, t: 'frame', x: 0, y: 0, w: 300, h: 300 }], 1, false],
    ['a locked item', [{ n: 1, x: 0, y: 0, lock: true }], 1, false],
    ['a viewer', two, 1, true],
  ])('shows no dots for %s', (_name, items, selected, readOnly) => {
    mount(items, selected, readOnly);
    expect(dotCount()).toBe(0);
  });

  it('starts the connector tool from a dot: drag to another item, one connector, one undo step', () => {
    const { store, ui } = mount(two, 1);
    const before = store.sortedItems().length;
    at('pointerDown', dot('r'), 100, 50);
    expect(ui.state.get().tool).toBe('connector');
    at('pointerMove', dot('r'), 200, 50);
    at('pointerMove', dot('r'), 350, 50);
    at('pointerUp', dot('r'), 350, 50);
    const created = store.sortedItems().filter((item) => item.t === 'connector');
    expect(created).toHaveLength(1);
    const connector = created[0];
    expect(connector?.c?.['a']).toMatchObject({ i: itemId(1), s: 'r' });
    expect(connector?.c?.['b']).toMatchObject({ i: itemId(2) });
    expect(ui.state.get().tool).toBe('select');
    expect(store.selection).toEqual([connector?.id]);
    store.undo();
    expect(store.sortedItems()).toHaveLength(before);
  });

  it('leaves the connector tool again after a press that was not a drag', () => {
    const { store, ui } = mount(two, 1);
    at('pointerDown', dot('b'), 50, 100);
    at('pointerUp', dot('b'), 50, 100);
    expect(store.sortedItems().filter((item) => item.t === 'connector')).toHaveLength(0);
    expect(ui.state.get().tool).toBe('select');
  });

  it('draws the route preview and the item it would attach to while dragging', () => {
    const { ui } = mount(two, 1);
    at('pointerDown', dot('r'), 100, 50);
    at('pointerMove', dot('r'), 200, 50);
    at('pointerMove', dot('r'), 350, 50);
    const preview = document.querySelector('[data-slot="connector-preview"] polyline');
    expect(preview).not.toBeNull();
    const target = document.querySelector<HTMLElement>('[data-slot="connector-target"]');
    expect(target?.style.left).toBe('300px');
    expect(target?.style.width).toBe('100px');
    at('pointerUp', dot('r'), 350, 50);
    expect(ui.preview.get()?.connectorPreview ?? null).toBeNull();
    expect(document.querySelector('[data-slot="connector-target"]')).toBeNull();
  });
});

describe('bends and waypoints (BD4 T1 e)', () => {
  const bend = (): HTMLElement => {
    const found = document.querySelector<HTMLElement>('[data-slot="add-bend"]');
    if (!found) throw new Error('no add-bend handle');
    return found;
  };
  const waypoints = (): HTMLElement[] =>
    Array.from(document.querySelectorAll<HTMLElement>('[data-slot="waypoint"]'));
  const stored = (store: ReturnType<typeof makeBoardStore>): unknown =>
    store.item(itemId(3))?.c?.['wp'];

  it('puts the add-bend handle on the middle of the line', () => {
    mount([...two, wire], 3);
    // The handle is 11 px, centred on (200, 50).
    expect(bend().style.left).toBe('194.5px');
    expect(bend().style.top).toBe('44.5px');
    expect(waypoints()).toHaveLength(0);
  });

  it('adds a waypoint when the handle is dragged, in one undo step; a click adds none', () => {
    const { store } = mount([...two, wire], 3);
    at('pointerDown', bend(), 200, 50);
    at('pointerUp', bend(), 200, 50);
    expect(stored(store)).toBeUndefined();
    at('pointerDown', bend(), 200, 50);
    at('pointerMove', bend(), 200, 150);
    at('pointerUp', bend(), 200, 150);
    expect(stored(store)).toEqual([[200, 150]]);
    expect(waypoints()).toHaveLength(1);
    store.undo();
    expect(stored(store)).toBeUndefined();
  });

  it('drags a waypoint, and removes it on a double click', () => {
    const { store } = mount([...two, { ...wire, c: { ...(wire.c ?? {}), wp: [[200, 150]] } }], 3);
    expect(waypoints()).toHaveLength(1);
    const first = waypoints()[0];
    if (!first) throw new Error('no waypoint');
    at('pointerDown', first, 200, 150);
    at('pointerMove', first, 220, 160);
    // Nothing is written until release.
    expect(stored(store)).toEqual([[200, 150]]);
    at('pointerUp', first, 220, 160);
    expect(stored(store)).toEqual([[220, 160]]);
    const moved = waypoints()[0];
    if (!moved) throw new Error('no waypoint');
    fireEvent.doubleClick(moved);
    expect(stored(store)).toBeUndefined();
    expect(waypoints()).toHaveLength(0);
  });

  const withWaypoints = (...points: number[][]): TestItem[] => [
    ...two,
    { ...wire, c: { ...(wire.c ?? {}), wp: points } },
  ];

  it('removes a waypoint on an alt-click, one undo step, and restores the automatic route', () => {
    const { store } = mount(withWaypoints([200, 150]), 3);
    const first = waypoints()[0];
    if (!first) throw new Error('no waypoint');
    fireEvent.pointerDown(first, {
      clientX: 200,
      clientY: 150,
      button: 0,
      altKey: true,
      pointerId: 1,
      pointerType: 'mouse',
    });
    fireEvent.pointerUp(first, {
      clientX: 200,
      clientY: 150,
      button: 0,
      altKey: true,
      pointerId: 1,
    });
    expect(stored(store)).toBeUndefined();
    expect(waypoints()).toHaveLength(0);
    store.undo();
    expect(stored(store)).toEqual([[200, 150]]);
  });

  it('an alt-click on one of two waypoints removes only that one', () => {
    const { store } = mount(withWaypoints([150, 150], [250, 150]), 3);
    const second = waypoints()[1];
    if (!second) throw new Error('no waypoint');
    fireEvent.pointerDown(second, { clientX: 250, clientY: 150, button: 0, altKey: true });
    expect(stored(store)).toEqual([[150, 150]]);
  });

  it('a double click removes a waypoint as one undo step', () => {
    const { store } = mount(withWaypoints([200, 150]), 3);
    const first = waypoints()[0];
    if (!first) throw new Error('no waypoint');
    fireEvent.doubleClick(first);
    expect(stored(store)).toBeUndefined();
    store.undo();
    expect(stored(store)).toEqual([[200, 150]]);
    store.undo();
    // Nothing else was written by the removal.
    expect(store.item(itemId(3))?.c?.['shape']).toBe('straight');
  });

  it('snaps a dragged waypoint to the anchors and the other waypoints, with a guide', () => {
    const { store } = mount(withWaypoints([150, 150], [250, 200]), 3);
    const first = waypoints()[0];
    if (!first) throw new Error('no waypoint');
    // The end anchors are (100, 50) and (300, 50); the other waypoint is (250, 200).
    at('pointerDown', first, 150, 150);
    at('pointerMove', first, 103, 197);
    expect(document.querySelectorAll('[data-slot="guide"]').length).toBeGreaterThan(0);
    at('pointerUp', first, 103, 197);
    // x snaps to the start anchor (100), y to the other waypoint (200).
    expect(stored(store)).toEqual([
      [100, 200],
      [250, 200],
    ]);
    expect(document.querySelector('[data-slot="guide"]')).toBeNull();
  });

  it('snaps a dragged waypoint to the grid only when the board grid is on', () => {
    const { store } = mount(withWaypoints([150, 150]), 3);
    const first = waypoints()[0];
    if (!first) throw new Error('no waypoint');
    at('pointerDown', first, 150, 150);
    at('pointerMove', first, 163, 177);
    at('pointerUp', first, 163, 177);
    expect(stored(store)).toEqual([[163, 177]]);
    act(() => {
      getMeta(store.doc).set('grid', true);
    });
    const moved = waypoints()[0];
    if (!moved) throw new Error('no waypoint');
    at('pointerDown', moved, 163, 177);
    at('pointerMove', moved, 166, 183);
    at('pointerUp', moved, 166, 183);
    // 20 is the default grid size.
    expect(stored(store)).toEqual([[160, 180]]);
  });

  it('snaps the new waypoint of an add-bend drag, and commits it as one undo step', () => {
    const { store } = mount([...two, wire], 3);
    at('pointerDown', bend(), 200, 50);
    at('pointerMove', bend(), 202, 140);
    at('pointerUp', bend(), 202, 140);
    // x aligns with nothing (anchors sit at 100 and 300): only the drag position is kept.
    expect(stored(store)).toEqual([[202, 140]]);
    store.undo();
    expect(stored(store)).toBeUndefined();
  });

  it('inserts a new waypoint in order, after the one it lies beyond', () => {
    const { store } = mount([...two, { ...wire, c: { ...(wire.c ?? {}), wp: [[150, 150]] } }], 3);
    // The longest segment of the bent route runs from the waypoint to the second item; its middle
    // is (225, 100), where the handle sits.
    const handle = bend();
    expect(handle.style.left).toBe('219.5px');
    at('pointerDown', handle, 225, 100);
    at('pointerMove', handle, 265, 160);
    at('pointerUp', handle, 265, 160);
    expect(stored(store)).toEqual([
      [150, 150],
      [265, 160],
    ]);
  });

  it('shows no handles for a viewer, a locked connector or while another tool is active', () => {
    mount([...two, wire], 3, true);
    expect(document.querySelector('[data-slot="add-bend"]')).toBeNull();
    document.body.innerHTML = '';
    mount([...two, { ...wire, lock: true }], 3);
    expect(document.querySelector('[data-slot="add-bend"]')).toBeNull();
    document.body.innerHTML = '';
    const { ui } = mount([...two, wire], 3);
    act(() => {
      ui.setTool('sticky');
    });
    expect(document.querySelector('[data-slot="add-bend"]')).toBeNull();
  });
});

describe('end handles (BD4 T1 e), the engine select tool', () => {
  it('frees an end dragged onto the empty canvas and attaches one dropped on an item', () => {
    const store = makeBoardStore([...two, { n: 4, x: 600, y: 0, w: 100, h: 100 }, wire]);
    const ui = fakeUi(store);
    store.select([itemId(3)]);
    ui.refreshIdle();
    expect(ui.preview.get()?.handles.map((handle) => handle.kind)).toEqual(['end-a', 'end-b']);
    // Free: the end at the second item is dragged onto empty canvas.
    ui.pointer(pointerAt('down', { x: 300, y: 50 }));
    ui.pointer(pointerAt('move', { x: 500, y: 300 }));
    ui.pointer(pointerAt('up', { x: 500, y: 300 }));
    const freed = store.item(itemId(3))?.c?.['b'];
    expect(freed).toMatchObject({ x: 500, y: 300 });
    expect(freed).not.toHaveProperty('i');
    // Attached: it is dragged onto the third item.
    store.select([itemId(3)]);
    ui.refreshIdle();
    ui.pointer(pointerAt('down', { x: 500, y: 300 }));
    ui.pointer(pointerAt('move', { x: 640, y: 60 }));
    ui.pointer(pointerAt('up', { x: 640, y: 60 }));
    expect(store.item(itemId(3))?.c?.['b']).toMatchObject({ i: itemId(4) });
    // Each drag is one undo step.
    store.undo();
    expect(store.item(itemId(3))?.c?.['b']).toMatchObject({ x: 500, y: 300 });
  });
});

describe('the label (BD4 T1 g)', () => {
  const input = (): HTMLInputElement => screen.getByRole('textbox', { name: 'Connector label' });

  it('edits the label on Enter over a selected connector, and writes it on Enter', async () => {
    const { store, ui } = mount([...two, wire], 3);
    act(() => {
      ui.key({ type: 'down', key: 'Enter', shift: false, alt: false, meta: false });
    });
    expect(ui.state.get().editingId).toBe(itemId(3));
    expect(input()).toHaveValue('became');
    await userEvent.clear(input());
    await userEvent.type(input(), 'yes{Enter}');
    const item = store.item(itemId(3));
    if (!item) throw new Error('connector missing');
    expect(connectorLabel(item)).toBe('yes');
    expect(ui.state.get().editingId).toBeNull();
    expect(screen.queryByRole('textbox', { name: 'Connector label' })).toBeNull();
    // One undo step takes the new label back.
    store.undo();
    const undone = store.item(itemId(3));
    expect(undone && connectorLabel(undone)).not.toBe('yes');
  });

  it('edits on a double click on the line', () => {
    const { ui } = mount([...two, wire], undefined);
    act(() => {
      ui.pointer(pointerAt('dblclick', { x: 200, y: 50 }));
    });
    expect(ui.state.get().editingId).toBe(itemId(3));
    expect(input()).toBeInTheDocument();
  });

  it('keeps the label on Escape', async () => {
    const { store, ui } = mount([...two, wire], 3);
    act(() => {
      ui.startEditing(itemId(3));
    });
    await userEvent.type(input(), 'x{Escape}');
    const item = store.item(itemId(3));
    expect(item && connectorLabel(item)).toBe('became');
    expect(ui.state.get().editingId).toBeNull();
  });

  it('removes the label when it is emptied, and writes it when the field loses focus', () => {
    const { store, ui } = mount([...two, wire], 3);
    act(() => {
      ui.startEditing(itemId(3));
    });
    fireEvent.change(input(), { target: { value: '' } });
    fireEvent.keyDown(input(), { key: 'Enter' });
    const emptied = store.item(itemId(3));
    expect(emptied && connectorLabel(emptied)).toBe('');
    act(() => {
      ui.startEditing(itemId(3));
    });
    fireEvent.change(input(), { target: { value: 'later' } });
    fireEvent.blur(input());
    const blurred = store.item(itemId(3));
    expect(blurred && connectorLabel(blurred)).toBe('later');
  });

  it('puts the editor on the label chip', () => {
    const { ui } = mount([...two, wire], 3);
    act(() => {
      ui.startEditing(itemId(3));
    });
    expect(input().style.left).toBe('200px');
    expect(input().style.top).toBe('50px');
    expect(input()).toHaveAttribute('data-bd-editor');
  });

  it('does not open for a viewer', () => {
    const { ui } = mount([...two, wire], 3, true);
    act(() => {
      ui.startEditing(itemId(3));
    });
    expect(ui.state.get().editingId).toBeNull();
  });
});

describe('the connector tool by pointer (BD4 T1 c)', () => {
  function tool() {
    const store = makeBoardStore([...two, { n: 4, x: 600, y: 0, w: 100, h: 100 }]);
    const ui = fakeUi(store);
    ui.setTool('connector');
    return { store, ui };
  }
  const drag = (ui: ReturnType<typeof fakeUi>, from: [number, number], to: [number, number]) => {
    ui.pointer(pointerAt('down', { x: from[0], y: from[1] }));
    ui.pointer(pointerAt('move', { x: (from[0] + to[0]) / 2, y: (from[1] + to[1]) / 2 }));
    ui.pointer(pointerAt('move', { x: to[0], y: to[1] }));
    ui.pointer(pointerAt('up', { x: to[0], y: to[1] }));
  };

  it('attaches both ends in one transaction, selects it and goes back to select', () => {
    const { store, ui } = tool();
    drag(ui, [50, 50], [350, 50]);
    const [connector] = store.sortedItems().filter((item) => item.t === 'connector');
    expect(connector?.c?.['a']).toMatchObject({ i: itemId(1) });
    expect(connector?.c?.['b']).toMatchObject({ i: itemId(2) });
    expect(store.selection).toEqual([connector?.id]);
    expect(ui.state.get().tool).toBe('select');
    store.undo();
    expect(store.sortedItems().filter((item) => item.t === 'connector')).toHaveLength(0);
  });

  it('leaves a free end where the pointer is released on empty canvas', () => {
    const { store, ui } = tool();
    drag(ui, [50, 50], [500, 400]);
    const [connector] = store.sortedItems().filter((item) => item.t === 'connector');
    expect(connector?.c?.['a']).toMatchObject({ i: itemId(1) });
    expect(connector?.c?.['b']).toMatchObject({ x: 500, y: 400 });
    expect(connector?.c?.['b']).not.toHaveProperty('i');
  });

  it('snaps to the side whose dot is within reach', () => {
    const { store, ui } = tool();
    drag(ui, [50, 50], [303, 50]);
    const [connector] = store.sortedItems().filter((item) => item.t === 'connector');
    expect(connector?.c?.['b']).toMatchObject({ i: itemId(2), s: 'l', o: 0.5 });
  });

  it('makes nothing from a click', () => {
    const { store, ui } = tool();
    ui.pointer(pointerAt('down', { x: 50, y: 50 }));
    ui.pointer(pointerAt('up', { x: 50, y: 50 }));
    expect(store.sortedItems().filter((item) => item.t === 'connector')).toHaveLength(0);
  });
});
