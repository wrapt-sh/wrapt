import { resolveWorldRect, setFramePresentation, type BoardItem } from '@wrapt/board-engine';
import { act, fireEvent, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { describe, expect, it } from 'vitest';
import { FrameDeleteDialog } from '../../components/shell/FrameDeleteDialog';
import { ItemLayer } from '../ItemLayer';
import { fakeUi, itemId, makeBoardStore, pointerAt, type TestItem } from '../test-support';

function must<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('expected a value');
  return value;
}

const frame: TestItem = {
  n: 1,
  t: 'frame',
  x: 0,
  y: 0,
  w: 600,
  h: 400,
  d: { title: 'Start' },
};

function item(store: ReturnType<typeof makeBoardStore>, n: number): BoardItem {
  return must(store.item(itemId(n)));
}

describe('the frame view (BD4 T2)', () => {
  it('draws the mockup markup: title bar with the name and the count, behind the other items', () => {
    const store = makeBoardStore([
      { n: 2, x: 20, y: 30, w: 100, h: 100, text: 'inside', parent: 1 },
      { ...frame, n: 1 },
    ]);
    // The frame was added after the sticky, so its rank is higher; it still sits behind.
    const { container } = render(<ItemLayer ui={fakeUi(store)} ids={[itemId(2), itemId(1)]} />);
    const el = container.querySelector<HTMLElement>('.bi.bi-frame');
    expect(el?.dataset['bi']).toBe(itemId(1));
    expect(el?.dataset['type']).toBe('frame');
    expect(el?.querySelector('.bi-ft .bi-ftn')?.textContent).toBe('Start');
    expect(el?.querySelector('.bi-ft .bi-fc')?.textContent).toBe('1');
    expect(el?.style.zIndex).toBe('0');
    expect(el?.style.width).toBe('600px');
    // Every other item keeps the box's own level (z-2), above the frame's 0, whatever its rank.
    const sticky = container.querySelector<HTMLElement>('.bi-sticky');
    expect(sticky?.style.zIndex).toBe('');
    expect(sticky?.className).toContain('z-[2]');
  });

  it('calls a frame without a title "Frame"', () => {
    const store = makeBoardStore([{ ...frame, d: {} }]);
    const { container } = render(<ItemLayer ui={fakeUi(store)} ids={[itemId(1)]} />);
    expect(container.querySelector('.bi-ftn')?.textContent).toBe('Frame');
  });

  it('keeps the count live: an item dropped in raises it, dragged out lowers it', () => {
    const store = makeBoardStore([frame, { n: 2, x: 700, y: 100 }]);
    const ui = fakeUi(store);
    const { container } = render(<ItemLayer ui={ui} ids={[itemId(1), itemId(2)]} />);
    const count = () => container.querySelector('.bi-fc')?.textContent;
    expect(count()).toBe('0');
    act(() => {
      ui.pointer(pointerAt('down', { x: 750, y: 150 }));
      ui.pointer(pointerAt('move', { x: 500, y: 150 }));
      ui.pointer(pointerAt('move', { x: 200, y: 150 }));
      ui.pointer(pointerAt('up', { x: 200, y: 150 }));
    });
    expect(count()).toBe('1');
    act(() => {
      ui.pointer(pointerAt('down', { x: 200, y: 150 }));
      ui.pointer(pointerAt('move', { x: 500, y: 150 }));
      ui.pointer(pointerAt('move', { x: 760, y: 150 }));
      ui.pointer(pointerAt('up', { x: 760, y: 150 }));
    });
    expect(count()).toBe('0');
  });

  it('selects a frame by its title and shows the selection outline', () => {
    const store = makeBoardStore([frame]);
    const ui = fakeUi(store);
    const { container } = render(<ItemLayer ui={ui} ids={[itemId(1)]} />);
    act(() => {
      ui.pointer(pointerAt('down', { x: 100, y: -12 }));
      ui.pointer(pointerAt('up', { x: 100, y: -12 }));
    });
    expect(store.selection).toEqual([itemId(1)]);
    expect(container.querySelector('.bi-frame.sel')).not.toBeNull();
  });
});

describe('renaming a frame (BD4 T2)', () => {
  const setup = () => {
    const store = makeBoardStore([frame]);
    const ui = fakeUi(store);
    const view = render(<ItemLayer ui={ui} ids={[itemId(1)]} />);
    return { store, ui, ...view };
  };

  it('opens a field on a double click of the title and keeps the new name on Enter', async () => {
    const { store, ui } = setup();
    fireEvent.doubleClick(screen.getByText('Start'));
    expect(ui.state.get().editingId).toBe(itemId(1));
    const field = await screen.findByRole('textbox', { name: 'Frame name' });
    expect(field).toHaveFocus();
    expect(field).toHaveValue('Start');
    await userEvent.clear(field);
    await userEvent.type(field, 'Sprint goals{Enter}');
    expect(item(store, 1).d['title']).toBe('Sprint goals');
    expect(ui.state.get().editingId).toBeNull();
    expect(screen.getByText('Sprint goals')).toBeInTheDocument();
    // The rename is one undo step.
    act(() => {
      store.undo();
    });
    expect(item(store, 1).d['title']).toBe('Start');
  });

  it('drops the change on Escape', async () => {
    const { store, ui } = setup();
    fireEvent.doubleClick(screen.getByText('Start'));
    const field = await screen.findByRole('textbox', { name: 'Frame name' });
    await userEvent.type(field, ' and more{Escape}');
    expect(item(store, 1).d['title']).toBe('Start');
    expect(ui.state.get().editingId).toBeNull();
  });

  it('keeps the name when the field loses focus, and clears an empty name to the default', async () => {
    const { store } = setup();
    fireEvent.doubleClick(screen.getByText('Start'));
    const field = await screen.findByRole('textbox', { name: 'Frame name' });
    await userEvent.clear(field);
    fireEvent.blur(field);
    expect(item(store, 1).d['title']).toBeUndefined();
    expect(screen.getByText('Frame')).toBeInTheDocument();
  });

  it('does not rename for a viewer or a locked frame', () => {
    const viewer = fakeUi(makeBoardStore([frame]), {}, true);
    const first = render(<ItemLayer ui={viewer} ids={[itemId(1)]} />);
    fireEvent.doubleClick(screen.getByText('Start'));
    expect(viewer.state.get().editingId).toBeNull();
    first.unmount();
    const locked = fakeUi(makeBoardStore([{ ...frame, lock: true }]));
    render(<ItemLayer ui={locked} ids={[itemId(1)]} />);
    fireEvent.doubleClick(screen.getByText('Start'));
    expect(locked.state.get().editingId).toBeNull();
  });
});

describe('frames and membership on the board (BD4 T2)', () => {
  it('drags out a frame with the frame tool', () => {
    const store = makeBoardStore([]);
    const ui = fakeUi(store);
    ui.setTool('frame');
    ui.pointer(pointerAt('down', { x: 100, y: 100 }));
    ui.pointer(pointerAt('move', { x: 300, y: 250 }));
    ui.pointer(pointerAt('up', { x: 300, y: 250 }));
    const frames = store.sortedItems().filter((one) => one.t === 'frame');
    expect(frames).toHaveLength(1);
    expect(frames[0]?.g).toEqual([100, 100, 200, 150, 0, null]);
    expect(ui.state.get().tool).toBe('select');
    const { container } = render(<ItemLayer ui={ui} ids={[must(frames[0]).id]} />);
    expect(container.querySelector('.bi-ftn')?.textContent).toBe('Frame');
  });

  it('puts a dropped item in the frame under its centre, in the same step as the move', () => {
    const store = makeBoardStore([frame, { n: 2, x: 700, y: 100 }]);
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 750, y: 150 }));
    ui.pointer(pointerAt('move', { x: 500, y: 150 }));
    ui.pointer(pointerAt('move', { x: 200, y: 150 }));
    ui.pointer(pointerAt('up', { x: 200, y: 150 }));
    // The parent is `g[5]`, and the position is relative to the frame's corner.
    expect(item(store, 2).g).toEqual([150, 100, 100, 100, 0, itemId(1)]);
    // The move and the membership are one transaction: one undo puts both back.
    store.undo();
    expect(item(store, 2).g).toEqual([700, 100, 100, 100, 0, null]);
  });

  it('clears the frame when the item is dragged out', () => {
    const store = makeBoardStore([frame, { n: 2, x: 100, y: 100, parent: 1 }]);
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 150, y: 150 }));
    ui.pointer(pointerAt('move', { x: 400, y: 150 }));
    ui.pointer(pointerAt('move', { x: 800, y: 150 }));
    ui.pointer(pointerAt('up', { x: 800, y: 150 }));
    expect(item(store, 2).g).toEqual([750, 100, 100, 100, 0, null]);
  });

  it('never nests frames: a frame dropped on a frame stays at the top level', () => {
    const store = makeBoardStore([
      frame,
      { n: 2, t: 'frame', x: 800, y: 0, w: 200, h: 200, d: { title: 'Other' } },
    ]);
    const ui = fakeUi(store);
    // Pick the second frame by its title strip and drop it into the first.
    ui.pointer(pointerAt('down', { x: 900, y: -10 }));
    ui.pointer(pointerAt('move', { x: 600, y: 100 }));
    ui.pointer(pointerAt('move', { x: 200, y: 150 }));
    ui.pointer(pointerAt('up', { x: 200, y: 150 }));
    expect(item(store, 2).g[5]).toBeNull();
    expect(item(store, 2).g[0]).toBeLessThan(800);
  });

  it('moves the children with their frame', () => {
    const store = makeBoardStore([frame, { n: 2, x: 50, y: 60, parent: 1 }]);
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 300, y: -10 }));
    ui.pointer(pointerAt('move', { x: 350, y: -10 }));
    ui.pointer(pointerAt('move', { x: 400, y: -10 }));
    ui.pointer(pointerAt('up', { x: 400, y: -10 }));
    expect(item(store, 1).g[0]).toBe(100);
    // The child keeps its frame-relative position, so its world position moved with the frame.
    expect(item(store, 2).g.slice(0, 2)).toEqual([50, 60]);
    expect(resolveWorldRect(store.items(), itemId(2))?.x).toBe(150);
  });

  it('takes a connector attached to a child with the frame', () => {
    const store = makeBoardStore([
      frame,
      { n: 2, x: 50, y: 60, parent: 1 },
      { n: 3, x: 800, y: 60 },
      {
        n: 4,
        t: 'connector',
        x: 0,
        y: 0,
        w: 0,
        h: 0,
        c: {
          a: { i: itemId(2), s: 'r', o: 0.5 },
          b: { i: itemId(3), s: 'l', o: 0.5 },
          shape: 'straight',
        },
      },
    ]);
    const ui = fakeUi(store);
    ui.pointer(pointerAt('down', { x: 300, y: -10 }));
    ui.pointer(pointerAt('move', { x: 350, y: -10 }));
    ui.pointer(pointerAt('move', { x: 400, y: -10 }));
    ui.pointer(pointerAt('up', { x: 400, y: -10 }));
    // The ends are item references, not points: they follow the moved child by themselves.
    expect(item(store, 4).c?.['a']).toMatchObject({ i: itemId(2) });
    expect(resolveWorldRect(store.items(), itemId(2))?.x).toBe(150);
  });

  it('presents a frame through the engine and keeps membership apart from the presentation rank', () => {
    const store = makeBoardStore([frame, { n: 2, x: 50, y: 60, parent: 1 }]);
    setFramePresentation(store, itemId(1), true);
    expect(item(store, 1).pr).not.toBeNull();
    expect(item(store, 2).g[5]).toBe(itemId(1));
    expect(item(store, 2).pr).toBeNull();
  });
});

describe('deleting a frame (BD4 T2)', () => {
  const withChildren = () =>
    makeBoardStore([
      { ...frame, x: 100, y: 50 },
      { n: 2, x: 50, y: 60, parent: 1, text: 'one' },
      { n: 3, x: 200, y: 80, parent: 1, text: 'two' },
    ]);

  it('deletes an empty frame at once', () => {
    const store = makeBoardStore([frame]);
    const ui = fakeUi(store);
    store.select([itemId(1)]);
    ui.run({ type: 'delete' });
    expect(ui.frameDelete.get()).toBeNull();
    expect(store.item(itemId(1))).toBeUndefined();
  });

  it('asks first when the frame holds items, and deletes nothing yet', () => {
    const store = withChildren();
    const ui = fakeUi(store);
    store.select([itemId(1)]);
    ui.run({ type: 'delete' });
    expect(ui.frameDelete.get()).toEqual([itemId(1)]);
    expect(store.items().size).toBe(3);
  });

  it('does not ask when the items go too, or for a viewer or a locked frame', () => {
    const all = withChildren();
    const ui = fakeUi(all);
    expect(ui.askFrameDelete([itemId(1), itemId(2), itemId(3)])).toBe(false);
    const viewer = fakeUi(withChildren(), {}, true);
    expect(viewer.askFrameDelete([itemId(1)])).toBe(false);
    const locked = fakeUi(
      makeBoardStore([
        { ...frame, lock: true },
        { n: 2, x: 50, y: 60, parent: 1 },
      ]),
    );
    expect(locked.askFrameDelete([itemId(1)])).toBe(false);
  });

  it('"Delete frame only" keeps the items where they were on screen', async () => {
    const store = withChildren();
    const ui = fakeUi(store);
    store.select([itemId(1)]);
    ui.run({ type: 'delete' });
    render(<FrameDeleteDialog ui={ui} />);
    expect(await screen.findByRole('dialog')).toHaveTextContent('Delete "Start"?');
    expect(screen.getByRole('dialog')).toHaveTextContent('It holds 2 items');
    await userEvent.click(screen.getByRole('button', { name: 'Delete frame only' }));
    expect(store.item(itemId(1))).toBeUndefined();
    // World positions: the frame was at (100, 50), the children at (150, 110) and (300, 130).
    expect(item(store, 2).g).toEqual([150, 110, 100, 100, 0, null]);
    expect(item(store, 3).g).toEqual([300, 130, 100, 100, 0, null]);
    expect(ui.frameDelete.get()).toBeNull();
    // One undo step brings the frame and its membership back.
    store.undo();
    expect(item(store, 1).t).toBe('frame');
    expect(item(store, 2).g[5]).toBe(itemId(1));
  });

  it('"Delete frame and items" removes everything in one step', async () => {
    const store = withChildren();
    const ui = fakeUi(store);
    store.select([itemId(1)]);
    ui.run({ type: 'delete' });
    render(<FrameDeleteDialog ui={ui} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Delete frame and items' }));
    expect(store.items().size).toBe(0);
    store.undo();
    expect(store.items().size).toBe(3);
  });

  it('cancels with Escape and changes nothing', async () => {
    const store = withChildren();
    const ui = fakeUi(store);
    store.select([itemId(1)]);
    ui.run({ type: 'delete' });
    render(<FrameDeleteDialog ui={ui} />);
    await screen.findByRole('dialog');
    await userEvent.keyboard('{Escape}');
    await waitFor(() => {
      expect(ui.frameDelete.get()).toBeNull();
    });
    expect(store.items().size).toBe(3);
  });

  it('is operable from the keyboard: Cancel has the focus, Tab reaches the answers', async () => {
    const store = withChildren();
    const ui = fakeUi(store);
    store.select([itemId(1)]);
    ui.run({ type: 'delete' });
    render(<FrameDeleteDialog ui={ui} />);
    const cancel = await screen.findByRole('button', { name: 'Cancel' });
    await waitFor(() => {
      expect(cancel).toHaveFocus();
    });
    await userEvent.tab();
    expect(screen.getByRole('button', { name: 'Delete frame only' })).toHaveFocus();
    await userEvent.keyboard('{Enter}');
    expect(store.item(itemId(1))).toBeUndefined();
    expect(store.item(itemId(2))).toBeDefined();
  });
});
