import { act, render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fakeUi, itemId, makeBoardStore, type TestItem } from '../../canvas/test-support';
import { CONNECTOR_STYLES_KEY } from '../../canvas/connectors/connector-styles';
import { ConnectorToolbar } from './ConnectorToolbar';
import { StyleToolbar } from './StyleToolbar';

beforeEach(() => {
  window.localStorage.clear();
});
afterEach(() => {
  vi.restoreAllMocks();
});

const two: TestItem[] = [
  { n: 1, x: 0, y: 0, w: 100, h: 100 },
  { n: 2, x: 300, y: 300, w: 100, h: 100 },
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
    b: { i: itemId(2), s: 't', o: 0.5 },
    shape: 'straight',
  },
};

function setup(items: TestItem[] = [...two, wire], readOnly = false) {
  const store = makeBoardStore(items);
  const ui = fakeUi(store, {}, readOnly);
  store.select([itemId(items.length)]);
  return { store, ui, ...render(<ConnectorToolbar ui={ui} />) };
}

const connector = (store: ReturnType<typeof makeBoardStore>) => store.item(itemId(3));

describe('the connector style toolbar (BD4 T1 f)', () => {
  it('shows over the selected connector, centred on it', () => {
    setup();
    const toolbar = screen.getByRole('toolbar', { name: 'Connector style' });
    // The straight line runs from (100, 50) to (350, 300): its box is centred at x 225.
    expect(toolbar).toHaveStyle({ left: '225px' });
    expect(toolbar).toHaveAttribute('data-bd-ui');
  });

  it('shows nothing for a viewer, no selection, or an item that is not a connector', () => {
    const viewer = setup([...two, wire], true);
    expect(screen.queryByRole('toolbar', { name: 'Connector style' })).toBeNull();
    viewer.unmount();
    const sticky = makeBoardStore(two);
    const ui = fakeUi(sticky);
    sticky.select([itemId(1)]);
    const view = render(<ConnectorToolbar ui={ui} />);
    expect(screen.queryByRole('toolbar', { name: 'Connector style' })).toBeNull();
    act(() => {
      sticky.clearSelection();
    });
    expect(screen.queryByRole('toolbar', { name: 'Connector style' })).toBeNull();
    view.unmount();
  });

  it('replaces the item toolbar: the item toolbar shows nothing for a connector', () => {
    const store = makeBoardStore([...two, wire]);
    const ui = fakeUi(store);
    store.select([itemId(3)]);
    render(<StyleToolbar ui={ui} />);
    expect(screen.queryByRole('toolbar', { name: 'Item style' })).toBeNull();
  });

  it('sets the shape, one undo step each', async () => {
    const { store } = setup();
    expect(screen.getByRole('button', { name: 'Straight' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    await userEvent.click(screen.getByRole('button', { name: 'Curved' }));
    expect(connector(store)?.c?.['shape']).toBe('curved');
    await userEvent.click(screen.getByRole('button', { name: 'Elbow' }));
    expect(connector(store)?.c?.['shape']).toBe('elbow');
    store.undo();
    expect(connector(store)?.c?.['shape']).toBe('curved');
    store.undo();
    expect(connector(store)?.c?.['shape']).toBe('straight');
  });

  it('sets the head at each end', async () => {
    const { store } = setup();
    await userEvent.click(screen.getByRole('button', { name: 'Start arrowhead' }));
    const start = screen.getByRole('group', { name: 'Start arrowhead' });
    await userEvent.click(screen.getByRole('button', { name: 'Triangle' }));
    expect(connector(store)?.c?.['ah']).toBe('triangle');
    expect(start).not.toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'End arrowhead' }));
    await userEvent.click(screen.getByRole('button', { name: 'None' }));
    expect(connector(store)?.c?.['bh']).toBe('none');
    store.undo();
    expect(connector(store)?.c?.['bh']).toBeUndefined();
    expect(connector(store)?.c?.['ah']).toBe('triangle');
  });

  it('sets colour, width and dash as style, one undo step each', async () => {
    const { store } = setup();
    await userEvent.click(screen.getByRole('button', { name: 'Colour' }));
    await userEvent.click(screen.getByRole('button', { name: 'Red' }));
    expect(connector(store)?.s['stroke']).toBe('bad');
    await userEvent.click(screen.getByRole('button', { name: 'Width' }));
    await userEvent.click(screen.getByRole('button', { name: 'Thick' }));
    expect(connector(store)?.s['sw']).toBe(4);
    await userEvent.click(screen.getByRole('button', { name: 'Dash' }));
    await userEvent.click(screen.getByRole('button', { name: 'Dashed' }));
    expect(connector(store)?.s['dash']).toBe('dashed');
    store.undo();
    expect(connector(store)?.s['dash']).toBeUndefined();
    expect(connector(store)?.s['sw']).toBe(4);
  });

  it('marks the current choice', async () => {
    setup([
      ...two,
      { ...wire, s: { stroke: 'good', sw: 1, dash: 'dotted' }, c: { ...wire.c, bh: 'dot' } },
    ]);
    await userEvent.click(screen.getByRole('button', { name: 'Colour' }));
    expect(screen.getByRole('button', { name: 'Green' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Width' }));
    expect(screen.getByRole('button', { name: 'Thin' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Dash' }));
    expect(screen.getByRole('button', { name: 'Dotted' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'End arrowhead' }));
    expect(screen.getByRole('button', { name: 'Dot' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('edits the label', async () => {
    const { ui } = setup();
    await userEvent.click(screen.getByRole('button', { name: 'Edit label' }));
    expect(ui.state.get().editingId).toBe(itemId(3));
  });

  it('deletes the connector, and undo brings it back', async () => {
    const { store } = setup();
    await userEvent.click(screen.getByRole('button', { name: 'Delete connector' }));
    expect(connector(store)).toBeUndefined();
    expect(store.item(itemId(1))).toBeDefined();
    store.undo();
    expect(connector(store)).toBeDefined();
  });

  it('opens the item menu from More', async () => {
    const { ui } = setup();
    await userEvent.click(screen.getByRole('button', { name: 'More' }));
    expect(ui.menu.get()?.id).toBe(itemId(3));
  });

  it('offers only the link and More for a locked connector', () => {
    setup([...two, { ...wire, lock: true }]);
    expect(screen.queryByRole('button', { name: 'Straight' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Delete connector' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Copy link to item' })).toBeInTheDocument();
  });
});

describe('the Styles menu (presets and saved styles)', () => {
  const wire2: TestItem = { ...wire, n: 4, c: { ...wire.c, shape: 'curved' } };
  const open = async (): Promise<void> => {
    await userEvent.click(screen.getByRole('button', { name: 'Styles' }));
  };

  it('lists the built-in presets and applies one in a single click, one undo step', async () => {
    const { store } = setup();
    await open();
    const menu = screen.getByRole('menu', { name: 'Connector styles' });
    for (const name of ['Default', 'Bold', 'Dashed', 'Dotted', 'Two-way', 'Relation']) {
      expect(menu).toContainElement(screen.getByRole('menuitem', { name }));
    }
    await userEvent.click(screen.getByRole('menuitem', { name: 'Bold' }));
    const item = connector(store);
    expect(item?.s['stroke']).toBe('ink');
    expect(item?.s['sw']).toBe(4);
    expect(item?.c?.['bh']).toBe('triangle');
    expect(item?.c?.['shape']).toBe('elbow');
    expect(menu).not.toBeInTheDocument();
    store.undo();
    expect(connector(store)?.s['stroke']).toBeUndefined();
    expect(connector(store)?.c?.['bh']).toBeUndefined();
    expect(connector(store)?.c?.['shape']).toBe('straight');
  });

  it('keeps the ends and the waypoints of the connector', async () => {
    const { store } = setup([...two, { ...wire, c: { ...wire.c, wp: [[150, 150]] } }]);
    await open();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Two-way' }));
    expect(connector(store)?.c?.['wp']).toEqual([[150, 150]]);
    expect(connector(store)?.c?.['a']).toEqual({ i: itemId(1), s: 'r', o: 0.5 });
  });

  it('styles every selected connector in one undo step', async () => {
    const store = makeBoardStore([...two, wire, wire2]);
    const ui = fakeUi(store);
    store.select([itemId(3), itemId(4)]);
    render(<ConnectorToolbar ui={ui} />);
    await open();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Dotted' }));
    for (const n of [3, 4]) {
      expect(store.item(itemId(n))?.s['dash']).toBe('dotted');
      expect(store.item(itemId(n))?.c?.['shape']).toBe('straight');
    }
    store.undo();
    expect(store.item(itemId(3))?.s['dash']).toBeUndefined();
    expect(store.item(itemId(4))?.s['dash']).toBeUndefined();
    expect(store.item(itemId(4))?.c?.['shape']).toBe('curved');
  });

  it('saves the current style under a name and applies it later', async () => {
    const { store } = setup([
      ...two,
      { ...wire, s: { stroke: 'good', sw: 1, dash: 'dotted' }, c: { ...wire.c, bh: 'dot' } },
    ]);
    await open();
    await userEvent.type(screen.getByRole('textbox', { name: 'Style name' }), 'Handoff');
    await userEvent.click(screen.getByRole('button', { name: 'Save current style' }));
    expect(screen.getByRole('menuitem', { name: 'Handoff' })).toBeInTheDocument();
    expect(window.localStorage.getItem(CONNECTOR_STYLES_KEY)).toContain('Handoff');
    await userEvent.click(screen.getByRole('menuitem', { name: 'Bold' }));
    expect(connector(store)?.s['stroke']).toBe('ink');
    await open();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Handoff' }));
    expect(connector(store)?.s['stroke']).toBe('good');
    expect(connector(store)?.s['sw']).toBe(1);
    expect(connector(store)?.s['dash']).toBe('dotted');
    expect(connector(store)?.c?.['bh']).toBe('dot');
    expect(connector(store)?.c?.['shape']).toBe('straight');
  });

  it('lists saved styles from an earlier visit and removes one', async () => {
    window.localStorage.setItem(
      CONNECTOR_STYLES_KEY,
      JSON.stringify([
        {
          id: 'a',
          name: 'Mine',
          style: { stroke: 'bad', sw: 3, dash: 'solid', ah: 'none', bh: 'arrow', shape: 'curved' },
        },
      ]),
    );
    setup();
    await open();
    expect(screen.getByRole('menuitem', { name: 'Mine' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Remove style Mine' }));
    expect(screen.queryByRole('menuitem', { name: 'Mine' })).toBeNull();
    expect(window.localStorage.getItem(CONNECTOR_STYLES_KEY)).not.toContain('Mine');
  });

  it('falls back to the presets when the storage cannot be read or written', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    const { store } = setup();
    await open();
    expect(screen.getAllByRole('menuitem')).toHaveLength(6);
    await userEvent.click(screen.getByRole('menuitem', { name: 'Dashed' }));
    expect(connector(store)?.s['dash']).toBe('dashed');
    // Saving still works for this visit, the write failure is swallowed.
    await open();
    await userEvent.type(screen.getByRole('textbox', { name: 'Style name' }), 'Session only');
    await userEvent.click(screen.getByRole('button', { name: 'Save current style' }));
    expect(screen.getByRole('menuitem', { name: 'Session only' })).toBeInTheDocument();
  });

  it('disables saving at 12 styles', async () => {
    const full = Array.from({ length: 12 }, (_, n) => ({
      id: `s${String(n)}`,
      name: `Style ${String(n)}`,
      style: { stroke: 'ink', sw: 2, dash: 'solid', ah: 'none', bh: 'arrow', shape: 'elbow' },
    }));
    window.localStorage.setItem(CONNECTOR_STYLES_KEY, JSON.stringify(full));
    setup();
    await open();
    await userEvent.type(screen.getByRole('textbox', { name: 'Style name' }), 'Thirteenth');
    expect(screen.getByRole('button', { name: 'Save current style' })).toBeDisabled();
  });

  it('offers no Styles for a locked connector', () => {
    setup([...two, { ...wire, lock: true }]);
    expect(screen.queryByRole('button', { name: 'Styles' })).toBeNull();
  });
});
