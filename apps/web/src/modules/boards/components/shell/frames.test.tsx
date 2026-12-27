import {
  createItem,
  presentedFrames,
  setFramePresentation,
  type BoardStore,
} from '@wrapt/board-engine';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { boardExtensions, ExtensionSlot } from '../../canvas/extensions';
import { frameUi, startPresenting } from '../../canvas/frames/frame-ui';
import { registerFrameExtensions } from '../../canvas/frames/register';
import { fakeUi, itemId, makeBoardStore, type TestItem } from '../../canvas/test-support';
import { FrameBarButtons } from './FrameBarButtons';
import { FramePanel } from './FramePanel';
import { itemMenuEntries } from './ItemMenu';
import { PresentMode } from './PresentMode';
import { StyleToolbar } from './StyleToolbar';

afterEach(() => {
  vi.restoreAllMocks();
});

const frame = (n: number, title: string, x: number): TestItem => ({
  n,
  t: 'frame',
  x,
  y: 0,
  w: 400,
  h: 300,
  d: { title },
});

/** Three frames A, B, C; B holds two stickies and C one. A and C are in the presentation. */
function board() {
  const store = makeBoardStore([
    frame(1, 'A', 0),
    frame(2, 'B', 500),
    frame(3, 'C', 1000),
    { n: 4, x: 20, y: 20, parent: 2, text: 'sticky one' },
    { n: 5, x: 150, y: 20, parent: 2, text: 'sticky two' },
    { n: 6, x: 20, y: 20, parent: 3, text: 'sticky three' },
  ]);
  setFramePresentation(store, itemId(3), true);
  setFramePresentation(store, itemId(1), true);
  return store;
}

const order = (store: BoardStore) => presentedFrames(store.sortedItems()).map((id) => id.slice(-1));

describe('the frame panel (BD4 T3)', () => {
  it('is a labelled panel with the tabs Frames and Outline, open on Frames', () => {
    render(<FramePanel ui={fakeUi(board())} />);
    expect(screen.getByRole('complementary', { name: 'Frames' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Frames' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByRole('button', { name: 'Outline' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
  });

  it('lists the presented frames first in presentation order, then the others', () => {
    render(<FramePanel ui={fakeUi(board())} />);
    const rows = screen.getAllByRole('group').filter((row) => row.hasAttribute('data-frame'));
    expect(rows.map((row) => row.getAttribute('aria-label'))).toEqual(['C', 'A', 'B']);
    const second = within(must(rows[1]));
    expect(second.getByText('2')).toBeInTheDocument();
    expect(second.getByRole('button', { name: 'Remove from presentation' })).toHaveAttribute(
      'aria-pressed',
      'true',
    );
    const third = within(must(rows[2]));
    expect(third.getByRole('button', { name: 'Add to presentation' })).toHaveAttribute(
      'aria-pressed',
      'false',
    );
    // B holds two items.
    expect(third.getByRole('button', { name: 'B, 2 items' })).toBeInTheDocument();
    expect(screen.getByText('2 of 3 in presentation')).toBeInTheDocument();
  });

  it('shows the empty state of a board without frames', () => {
    render(<FramePanel ui={fakeUi(makeBoardStore([]))} />);
    expect(screen.getByText('No frames yet. Press F to add one.')).toBeInTheDocument();
    expect(screen.getByText('0 of 0 in presentation')).toBeInTheDocument();
  });

  it('follows the document: an item dropped in changes the count at once', () => {
    const store = board();
    render(<FramePanel ui={fakeUi(store)} />);
    expect(screen.getByRole('button', { name: 'B, 2 items' })).toBeInTheDocument();
    act(() => {
      createItem(store, 'sticky', { x: 520, y: 50, frame: itemId(2) });
    });
    expect(screen.getByRole('button', { name: 'B, 3 items' })).toBeInTheDocument();
    act(() => {
      setFramePresentation(store, itemId(2), true);
    });
    expect(screen.getByText('3 of 3 in presentation')).toBeInTheDocument();
  });

  it('zooms to the frame and selects it when its row is clicked', async () => {
    const store = board();
    const ui = fakeUi(store);
    render(<FramePanel ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'B, 2 items' }));
    expect(store.selection).toEqual([itemId(2)]);
    // The frame's centre (700, 150) is in the middle of the 1440 x 900 canvas.
    const { x, y, zoom } = store.viewport;
    expect(700 * zoom + x).toBeCloseTo(720, 0);
    expect(150 * zoom + y).toBeCloseTo(450 + 16 * zoom, 0);
    expect(zoom).toBeGreaterThan(1);
  });

  it('adds a frame to the presentation and removes it, one undo step each', async () => {
    const store = board();
    render(<FramePanel ui={fakeUi(store)} />);
    await userEvent.click(
      within(screen.getByRole('group', { name: 'B' })).getByRole('button', {
        name: 'Add to presentation',
      }),
    );
    expect(order(store)).toEqual(['3', '1', '2']);
    await userEvent.click(
      within(screen.getByRole('group', { name: 'C' })).getByRole('button', {
        name: 'Remove from presentation',
      }),
    );
    expect(order(store)).toEqual(['1', '2']);
    act(() => {
      store.undo();
    });
    expect(order(store)).toEqual(['3', '1', '2']);
    expect(screen.getByText('3 of 3 in presentation')).toBeInTheDocument();
  });

  it('reorders the presentation by dragging a row onto another', () => {
    const store = board();
    render(<FramePanel ui={fakeUi(store)} />);
    const dataTransfer = { effectAllowed: 'none' };
    const c = screen.getByRole('group', { name: 'C' });
    const a = screen.getByRole('group', { name: 'A' });
    expect(c).toHaveAttribute('draggable', 'true');
    // B is not presented, so it is not draggable.
    expect(screen.getByRole('group', { name: 'B' })).toHaveAttribute('draggable', 'false');
    fireEvent.dragStart(c, { dataTransfer });
    fireEvent.dragOver(a, { dataTransfer });
    fireEvent.drop(a, { dataTransfer });
    expect(order(store)).toEqual(['1', '3']);
    act(() => {
      store.undo();
    });
    expect(order(store)).toEqual(['3', '1']);
  });

  it('reorders from the keyboard with Alt and the arrows', () => {
    const store = board();
    render(<FramePanel ui={fakeUi(store)} />);
    fireEvent.keyDown(screen.getByRole('group', { name: 'C' }), { key: 'ArrowDown', altKey: true });
    expect(order(store)).toEqual(['1', '3']);
    fireEvent.keyDown(screen.getByRole('group', { name: 'C' }), { key: 'ArrowUp', altKey: true });
    expect(order(store)).toEqual(['3', '1']);
  });

  it('lists the items in the Outline tab and zooms to the one clicked', async () => {
    const store = board();
    render(<FramePanel ui={fakeUi(store)} />);
    await userEvent.click(screen.getByRole('button', { name: 'Outline' }));
    expect(screen.getByRole('button', { name: 'Outline' })).toHaveAttribute('aria-pressed', 'true');
    const rows = screen.getAllByRole('button').filter((b) => b.hasAttribute('data-item'));
    expect(rows.map((row) => row.textContent)).toEqual([
      'A',
      'B',
      'C',
      'sticky one',
      'sticky two',
      'sticky three',
    ]);
    await userEvent.click(screen.getByRole('button', { name: 'sticky two' }));
    expect(store.selection).toEqual([itemId(5)]);
  });

  it('keeps the viewer to looking: no toggle, no drag, but zoom and Present work', async () => {
    const store = board();
    const notify = vi.fn();
    const ui = fakeUi(store, { notify }, true);
    render(<FramePanel ui={ui} />);
    for (const button of screen.getAllByRole('button', { name: /presentation$/ })) {
      expect(button).toBeDisabled();
    }
    expect(screen.getByRole('group', { name: 'C' })).toHaveAttribute('draggable', 'false');
    await userEvent.click(screen.getByRole('button', { name: 'Present' }));
    expect(frameUi(ui).step.get()).toBe(0);
  });

  it('tells the person to add frames first when Present has nothing to show', async () => {
    const notify = vi.fn();
    const ui = fakeUi(makeBoardStore([frame(1, 'A', 0)]), { notify });
    render(<FramePanel ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Present' }));
    expect(notify).toHaveBeenCalledWith('Add frames to the presentation first');
    expect(frameUi(ui).step.get()).toBeNull();
  });
});

function must<T>(value: T | undefined): T {
  if (value === undefined) throw new Error('expected a value');
  return value;
}

describe('the bar buttons (BD4 T3)', () => {
  it('Present starts the presentation and the switch shows or hides the panel', async () => {
    const ui = fakeUi(board());
    render(
      <>
        <FrameBarButtons ui={ui} />
        <FramePanel ui={ui} />
      </>,
    );
    const toggle = screen.getByRole('button', { name: 'Frames panel' });
    expect(toggle).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(toggle);
    expect(toggle).toHaveAttribute('aria-pressed', 'false');
    expect(screen.queryByRole('complementary', { name: 'Frames' })).toBeNull();
    await userEvent.click(toggle);
    expect(screen.getByRole('complementary', { name: 'Frames' })).toBeInTheDocument();
    // The bar's Present is the first button named Present; the panel has its own.
    await userEvent.click(screen.getAllByRole('button', { name: 'Present' })[0] ?? toggle);
    expect(frameUi(ui).step.get()).toBe(0);
  });
});

describe('Present mode (BD4 T3)', () => {
  const start = () => {
    const store = board();
    const ui = fakeUi(store);
    const view = render(<PresentMode ui={ui} />);
    act(() => {
      startPresenting(ui);
    });
    return { store, ui, ...view };
  };

  it('is nothing until it starts, then a modal full-screen dialog on the first presented frame', () => {
    const store = board();
    const ui = fakeUi(store);
    render(<PresentMode ui={ui} />);
    expect(screen.queryByRole('dialog')).toBeNull();
    act(() => {
      startPresenting(ui);
    });
    const dialog = screen.getByRole('dialog', { name: 'Presentation: C' });
    expect(dialog).toHaveAttribute('aria-modal', 'true');
    expect(dialog).toHaveClass('fixed', 'inset-0');
    expect(dialog).toHaveFocus();
    expect(screen.getByText('1 / 2')).toBeInTheDocument();
    // The frame is drawn with its name and the items inside it.
    expect(within(dialog).getByText('sticky three')).toBeInTheDocument();
    expect(dialog.querySelector(`[data-bi="${itemId(3)}"] .bi-ftn`)?.textContent).toBe('C');
  });

  it('is a view: no selection outline, no cursors, and the board viewport is not moved', () => {
    const store = board();
    store.select([itemId(1)]);
    const before = store.viewport;
    const ui = fakeUi(store);
    render(<PresentMode ui={ui} />);
    act(() => {
      startPresenting(ui);
    });
    expect(store.selection).toEqual([]);
    expect(screen.getByRole('dialog').querySelector('.sel')).toBeNull();
    expect(screen.getByRole('dialog').querySelector('[data-slot="cursor"]')).toBeNull();
    expect(store.viewport).toEqual(before);
  });

  it('steps with ArrowRight, ArrowDown, Space and a click, and back with ArrowLeft and ArrowUp', async () => {
    start();
    const key = (name: string) => {
      fireEvent.keyDown(screen.getByRole('dialog'), { key: name });
    };
    key('ArrowRight');
    expect(screen.getByText('2 / 2')).toBeInTheDocument();
    expect(screen.getByRole('dialog', { name: 'Presentation: A' })).toBeInTheDocument();
    // The end holds: there is no frame after the last one.
    key('ArrowDown');
    key(' ');
    expect(screen.getByText('2 / 2')).toBeInTheDocument();
    key('ArrowLeft');
    expect(screen.getByText('1 / 2')).toBeInTheDocument();
    key('ArrowLeft');
    expect(screen.getByText('1 / 2')).toBeInTheDocument();
    key(' ');
    key('ArrowUp');
    expect(screen.getByText('1 / 2')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Advance' }));
    expect(screen.getByText('2 / 2')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Previous frame' }));
    expect(screen.getByText('1 / 2')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Next frame' }));
    expect(screen.getByText('2 / 2')).toBeInTheDocument();
  });

  it('leaves with Escape or Exit and gives the focus back', async () => {
    const store = board();
    const ui = fakeUi(store);
    render(
      <>
        <button type="button">Elsewhere</button>
        <PresentMode ui={ui} />
      </>,
    );
    screen.getByRole('button', { name: 'Elsewhere' }).focus();
    act(() => {
      startPresenting(ui);
    });
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(frameUi(ui).step.get()).toBeNull();
    expect(screen.getByRole('button', { name: 'Elsewhere' })).toHaveFocus();
    act(() => {
      startPresenting(ui);
    });
    await userEvent.click(screen.getByRole('button', { name: 'Exit' }));
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('keeps the board shortcuts out: a key does not reach the document while presenting', () => {
    start();
    const seen = vi.fn();
    document.addEventListener('keydown', seen);
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'ArrowRight' });
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'n' });
    document.removeEventListener('keydown', seen);
    expect(seen).not.toHaveBeenCalled();
  });

  it('ends when the last frame leaves the presentation', () => {
    const { store } = start();
    act(() => {
      setFramePresentation(store, itemId(3), false);
      setFramePresentation(store, itemId(1), false);
    });
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('keeps to the last frame when the presentation shrinks under it', () => {
    const { store } = start();
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'ArrowRight' });
    act(() => {
      setFramePresentation(store, itemId(1), false);
    });
    expect(screen.getByText('1 / 1')).toBeInTheDocument();
    expect(screen.getByRole('dialog', { name: 'Presentation: C' })).toBeInTheDocument();
  });
});

describe('the frame extensions (BD4 T2, T3)', () => {
  it('plug the panel in the left slot and Present in the overlay slot, and unplug', async () => {
    const store = board();
    const ui = fakeUi(store);
    const off = registerFrameExtensions();
    render(
      <>
        <ExtensionSlot ui={ui} slot="panels" />
        <ExtensionSlot ui={ui} slot="overlays" />
      </>,
    );
    expect(screen.getByRole('complementary', { name: 'Frames' })).toBeInTheDocument();
    act(() => {
      startPresenting(ui);
    });
    await waitFor(() => {
      expect(screen.getByRole('dialog', { name: 'Presentation: C' })).toBeInTheDocument();
    });
    act(() => {
      off();
    });
    expect(screen.queryByRole('complementary', { name: 'Frames' })).toBeNull();
    expect(boardExtensions.panels.list().some((r) => r.id === 'frames.panel')).toBe(false);
  });

  it('adds "Rename frame" to a frame menu only, and Delete asks first for a full frame', () => {
    const store = board();
    const ui = fakeUi(store);
    const off = registerFrameExtensions();
    try {
      const frameEntries = itemMenuEntries(ui, itemId(2));
      const rename = frameEntries.find((entry) => entry.id === 'rename-frame');
      expect(rename?.label).toBe('Rename frame');
      expect(itemMenuEntries(ui, itemId(4)).some((entry) => entry.id === 'rename-frame')).toBe(
        false,
      );
      rename?.run();
      expect(ui.state.get().editingId).toBe(itemId(2));
      ui.stopEditing();
      frameEntries.find((entry) => entry.id === 'delete')?.run();
      expect(ui.frameDelete.get()).toEqual([itemId(2)]);
      expect(store.item(itemId(2))).toBeDefined();
    } finally {
      off();
    }
  });
});

describe('the frame colour (BD4 T2)', () => {
  it('offers a fill for a frame in the style toolbar and writes it as one step', async () => {
    const store = board();
    const ui = fakeUi(store);
    store.select([itemId(2)]);
    render(<StyleToolbar ui={ui} />);
    await userEvent.click(screen.getByRole('button', { name: 'Fill' }));
    expect(screen.getByRole('button', { name: 'Default' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Light blue' }));
    expect(store.item(itemId(2))?.s['fill']).toBe('light_blue');
    act(() => {
      store.undo();
    });
    expect(store.item(itemId(2))?.s['fill']).toBeUndefined();
  });
});
